use std::sync::Arc;
use teloxide::{dispatching::UpdateFilterExt, dptree, prelude::*, types::ParseMode};

use tg_ai_bot_teloxide::{config, db, features, llm, state, telegram};

use config::Config;
use db::telegram::refresh_known_member_snapshots;
use db::{build_pool, migrate};
use features::jobs::worker::WorkerSupervisor;
#[cfg(feature = "spam-sync")]
use features::spam_reputation::SpamReputationStore;
#[cfg(feature = "moderation")]
use features::spam_review::review_delivery_enabled;
#[cfg(feature = "moderation")]
use features::user_profiles::enrichment::spawn_profile_refresh_intent_reconciler;
use features::user_profiles::enrichment::spawn_profile_refresh_workers;
use llm::genai_transport::GenAiTransport;
use state::AppState;
use telegram::command_handler::handle_command;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let explicit_env_file = std::env::var("ENV_FILE").ok();
    let env_file = explicit_env_file.as_deref().unwrap_or(".env");
    if explicit_env_file.is_some() {
        dotenvy::from_filename(env_file)
            .map_err(|error| anyhow::anyhow!("failed to load {env_file}: {error}"))?;
    } else {
        dotenvy::dotenv().ok();
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,teloxide=info".into()),
        )
        .init();

    let config = Config::from_env()?;
    config.validate_runtime_secrets()?;
    #[cfg(feature = "ask")]
    if config.ask_python_sandbox_enabled {
        features::ask::python_sandbox::AskPythonSandbox::validate_runtime(&config).await?;
    }
    tracing::info!(
        instance_id = %config.community.instance.id,
        instance_name = %config.community.instance.display_name,
        risk_profile = ?config.community.moderation.risk_profile,
        "starting configured community instance"
    );
    for chat_id in config.managed_chat_ids() {
        if let Some(chat) = config.chat_by_id(chat_id) {
            tracing::info!(chat_key = %chat.key, chat_id, "managed Telegram chat");
        }
    }
    GenAiTransport::cached(config.llm_proxy_url.as_deref())?;
    let bot = Bot::from_env().parse_mode(ParseMode::Html);
    let me = telegram::preflight::preflight_bot_capabilities(
        &bot,
        &config,
        telegram::preflight::PrivacyPolicy::from_env()?,
    )
    .await?;
    #[cfg(not(feature = "ask"))]
    let _ = me;
    #[cfg(feature = "ask")]
    let bot_identity = if config.community.ask.gateway.mention_enabled
        || config.community.ask.gateway.reply_to_bot_enabled
    {
        let username = me.username_opt().filter(|name| !name.is_empty());
        let has_alias = me
            .active_usernames
            .iter()
            .flatten()
            .any(|name| !name.is_empty());
        if config.community.ask.gateway.mention_enabled && username.is_none() && !has_alias {
            anyhow::bail!(
                "ask.gateway.mention_enabled requires a Telegram bot username from getMe"
            );
        }
        Some(state::TelegramBotIdentity {
            user_id: me.id.0 as i64,
            username: username.map(str::to_owned),
        })
    } else {
        None
    };
    let pool = build_pool().await?;
    migrate(&pool).await?;
    let health = Arc::new(features::health::HealthRegistry::new());
    features::health::HealthRegistry::install_global(Arc::clone(&health));
    let mut workers = WorkerSupervisor::new();
    #[cfg(feature = "moderation")]
    if config.community.moderation.enabled {
        if let Err(err) =
            features::url_relations::refresh_configured_linked_chats(bot.inner(), &pool, &config)
                .await
        {
            tracing::warn!(%err, "failed to refresh configured Telegram linked chats at startup");
        }
        features::url_relations::spawn_linked_chat_refresh_worker(
            &mut workers,
            bot.inner().clone(),
            pool.clone(),
            config.clone(),
        );
    }
    if let Err(err) = refresh_known_member_snapshots(&bot, &pool, &config).await {
        tracing::warn!(%err, "failed to refresh member snapshots");
    }
    #[cfg(feature = "spam-sync")]
    let spam_reputation_store = if config.community.spam_reputation.enabled {
        let path = config
            .community
            .spam_reputation
            .sqlite_path
            .as_deref()
            .expect("enabled spam reputation config was validated");
        let store = SpamReputationStore::connect(path).await?;
        let chat_ids = features::spam_reputation::reputation_chat_ids(&config);
        match store
            .synchronize_instance(&pool, &config.community.instance.id, &chat_ids)
            .await
        {
            Ok(summary) => tracing::info!(
                spammer_count = summary.spammer_count,
                source_decision_count = summary.source_decision_count,
                "synchronized shared spam reputation at startup"
            ),
            Err(err) => {
                tracing::warn!(%err, "initial shared spam reputation sync failed; background worker will retry")
            }
        }
        Some(store)
    } else {
        None
    };

    let state = AppState::new(pool, config).with_health(health);
    #[cfg(feature = "moderation")]
    if state.config.community.moderation.url_feed_enabled {
        features::url_feeds::spawn_worker(
            &mut workers,
            state.url_feed_snapshot.clone(),
            Arc::clone(&state.config),
        );
    }
    #[cfg(feature = "ask")]
    let state = match bot_identity {
        Some(identity) => state.with_telegram_bot_identity(identity),
        None => state,
    };
    #[cfg(feature = "ask")]
    features::ask::conversation_memory::spawn_memory_expiry_worker(
        &mut workers,
        state.pool.clone(),
    );
    #[cfg(feature = "spam-sync")]
    let state = match spam_reputation_store {
        Some(store) => state.with_spam_reputation(store),
        None => state,
    };
    #[cfg(feature = "spam-sync")]
    features::spam_reputation::spawn_sync_worker(
        &mut workers,
        state.spam_reputation.clone(),
        state.pool.clone(),
        Arc::clone(&state.config),
    );
    #[cfg(feature = "moderation")]
    if state.config.community.moderation.qr_evidence_enabled {
        features::qr_url::spawn_worker(&mut workers, bot.inner().clone(), state.clone());
    }
    #[cfg(feature = "moderation")]
    features::decision_audit::service::spawn_worker(
        &mut workers,
        bot.inner().clone(),
        state.pool.clone(),
        Arc::clone(&state.config),
    )?;
    let profile_refresh_queue = spawn_profile_refresh_workers(
        &mut workers,
        bot.inner().clone(),
        state.pool.clone(),
        Arc::clone(&state.config),
        #[cfg(feature = "moderation")]
        state.url_feed_snapshot.clone(),
    );
    #[cfg(feature = "moderation")]
    if state.config.new_user_audit_enabled {
        spawn_profile_refresh_intent_reconciler(
            &mut workers,
            state.pool.clone(),
            Arc::clone(&state.config),
            state.url_feed_snapshot.clone(),
        );
    }
    features::spammer_avatar_embeddings::spawn_worker(
        &mut workers,
        bot.inner().clone(),
        state.pool.clone(),
        Arc::clone(&state.config),
    );
    #[cfg(feature = "moderation")]
    if state.config.new_user_audit_enabled {
        features::new_user_audit::service::spawn_worker(
            &mut workers,
            bot.inner().clone(),
            state.pool.clone(),
            Arc::clone(&state.config),
        );
    }
    #[cfg(feature = "moderation")]
    if state.config.community.moderation.captcha_enabled
        && !state.config.community.moderation.captcha_dry_run
    {
        features::risk_captcha::spawn_worker(
            &mut workers,
            bot.inner().clone(),
            state.pool.clone(),
            Arc::clone(&state.config),
        );
    }
    #[cfg(feature = "moderation")]
    if state.config.new_user_audit_enabled
        || review_delivery_enabled(&state.config.community.moderation)
    {
        features::spam_review::spawn_delivery_worker(
            &mut workers,
            bot.inner().clone(),
            state.pool.clone(),
            Arc::clone(&state.config),
        );
    }
    #[cfg(feature = "moderation")]
    if state
        .config
        .community
        .chats
        .values()
        .any(|chat| chat.reports)
    {
        features::reports::spawn_delivery_worker(
            &mut workers,
            bot.inner().clone(),
            state.pool.clone(),
        );
    }
    #[cfg(feature = "auto-comment")]
    if state.config.community.first_comment.enabled {
        features::first_comment::pipeline::spawn_worker(&mut workers, bot.clone(), state.clone());
    }
    features::memory::service::spawn_post_history_worker(
        &mut workers,
        state.pool.clone(),
        Arc::clone(&state.config),
    );
    features::chat_retrieval::spawn_embedding_worker(
        &mut workers,
        state.pool.clone(),
        Arc::clone(&state.config),
    );
    #[cfg(feature = "voice")]
    features::voice::pipeline::spawn_transcription_worker(&mut workers, bot.clone(), state.clone());

    let handler = telegram::router::build(telegram::router::Routes {
        command: dptree::filter_map(telegram::router::parse_bot_command).endpoint(handle_command),
        message: dptree::endpoint(telegram::updates::handle_message),
        reaction: Update::filter_message_reaction_updated()
            .endpoint(telegram::updates::handle_message_reaction),
        reaction_count: Update::filter_message_reaction_count_updated()
            .endpoint(telegram::updates::handle_message_reaction_count),
        edited_message: Update::filter_edited_message()
            .endpoint(telegram::updates::handle_edited_message),
        #[cfg(feature = "moderation")]
        callback: Update::filter_callback_query()
            .endpoint(telegram::callbacks::handle_callback_query),
        chat_member: Update::filter_chat_member().endpoint(telegram::updates::handle_chat_member),
        my_chat_member: Update::filter_my_chat_member()
            .endpoint(telegram::updates::handle_bot_membership_change),
    });

    let mut dispatcher = Dispatcher::builder(bot, handler)
        .dependencies(dptree::deps![state, profile_refresh_queue])
        .enable_ctrlc_handler()
        .build();

    workers.supervise_until(dispatcher.dispatch()).await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use teloxide::types::{Update, UpdateKind};

    #[test]
    fn synthetic_update_shapes_cover_hidden_links_edits_bots_and_anonymous_senders() {
        let hidden_link: Update = serde_json::from_value(serde_json::json!({
            "update_id": 1002,
            "message": {
                "message_id": 1002,
                "date": 1700000000,
                "chat": {"id": -1001000000001_i64, "type": "supergroup"},
                "from": {"id": 900000002, "is_bot": false, "first_name": "Synthetic user"},
                "text": "read this",
                "entities": [{"type": "text_link", "offset": 0, "length": 4, "url": "https://example.org/landing"}]
            }
        }))
        .unwrap();
        let anonymous: Update = serde_json::from_value(serde_json::json!({
            "update_id": 1003,
            "message": {
                "message_id": 1003,
                "date": 1700000000,
                "chat": {"id": -1001000000001_i64, "type": "supergroup"},
                "sender_chat": {"id": -1001000000002_i64, "type": "channel", "title": "Synthetic sender"},
                "text": "anonymous synthetic post"
            }
        }))
        .unwrap();
        let bot_sender: Update = serde_json::from_value(serde_json::json!({
            "update_id": 1004,
            "message": {
                "message_id": 1004,
                "date": 1700000000,
                "chat": {"id": -1001000000001_i64, "type": "supergroup"},
                "from": {"id": 900000003, "is_bot": true, "first_name": "Synthetic helper"},
                "text": "synthetic bot message"
            }
        }))
        .unwrap();
        let edited: Update = serde_json::from_value(serde_json::json!({
            "update_id": 1005,
            "edited_message": {
                "message_id": 1005,
                "date": 1700000000,
                "edit_date": 1700000001,
                "chat": {"id": -1001000000001_i64, "type": "supergroup"},
                "from": {"id": 900000002, "is_bot": false, "first_name": "Synthetic user"},
                "text": "edited synthetic message"
            }
        }))
        .unwrap();

        let UpdateKind::Message(message) = hidden_link.kind else {
            panic!("hidden-link fixture must use the message update variant");
        };
        let entities = message
            .entities()
            .expect("text link fixture must retain text entities");
        assert_eq!(entities.len(), 1);
        assert!(matches!(
            &entities[0].kind,
            teloxide::types::MessageEntityKind::TextLink { url }
                if url.as_str() == "https://example.org/landing"
        ));

        let UpdateKind::Message(message) = anonymous.kind else {
            panic!("anonymous fixture must use the message update variant");
        };
        assert!(message.from.is_none());
        assert!(message.sender_chat.is_some());

        let UpdateKind::Message(message) = bot_sender.kind else {
            panic!("bot fixture must use the message update variant");
        };
        assert!(message.from.is_some_and(|sender| sender.is_bot));

        assert!(matches!(edited.kind, UpdateKind::EditedMessage(_)));
    }
}
