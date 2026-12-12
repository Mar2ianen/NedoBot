//! Composition root: builds and runs the whole application.
//!
//! Extracted from the binary `src/main.rs` without behavior changes:
//! startup order, worker registration order/gates, dispatcher wiring and
//! the single `WorkerSupervisor` lifecycle (ctrlc via teloxide handler,
//! bounded drain) are preserved exactly. The binary crate now contains
//! only `#[tokio::main]` forwarding here.

use std::sync::Arc;

use teloxide::{
    dispatching::{Dispatcher, UpdateFilterExt},
    dptree,
    prelude::*,
    types::ParseMode,
};

use crate::{
    config::Config,
    db::telegram::refresh_known_member_snapshots,
    db::{build_pool, migrate},
    features::{self, jobs::worker::WorkerSupervisor},
    llm::genai_transport::GenAiTransport,
    state::AppState,
    telegram::{self, command_handler::handle_command},
};

#[cfg(feature = "spam-sync")]
use crate::features::spam_reputation::SpamReputationStore;
#[cfg(feature = "moderation")]
use crate::features::spam_review::review_delivery_enabled;
#[cfg(feature = "moderation")]
use crate::features::user_profiles::enrichment::spawn_profile_refresh_intent_reconciler;
use crate::features::user_profiles::enrichment::spawn_profile_refresh_workers;
#[cfg(feature = "ask")]
use crate::state;

fn load_environment() -> anyhow::Result<()> {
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

    Ok(())
}

async fn register_workers(
    workers: &mut WorkerSupervisor,
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    state: AppState,
    #[cfg(feature = "ask")] bot_identity: Option<crate::state::TelegramBotIdentity>,
    #[cfg(feature = "spam-sync")] spam_reputation_store: Option<SpamReputationStore>,
) -> anyhow::Result<(
    AppState,
    crate::features::user_profiles::enrichment::ProfileRefreshQueue,
)> {
    #[cfg(feature = "moderation")]
    if state.config.community.moderation.url_feed_enabled {
        features::url_feeds::spawn_worker(
            workers,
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
    features::ask::conversation_memory::spawn_memory_expiry_worker(workers, state.pool.clone());
    #[cfg(feature = "spam-sync")]
    let state = match spam_reputation_store {
        Some(store) => state.with_spam_reputation(store),
        None => state,
    };
    #[cfg(feature = "spam-sync")]
    features::spam_reputation::spawn_sync_worker(
        workers,
        state.spam_reputation.clone(),
        state.pool.clone(),
        Arc::clone(&state.config),
    );
    #[cfg(feature = "moderation")]
    if state.config.community.moderation.qr_evidence_enabled {
        features::qr_url::spawn_worker(workers, bot.inner().clone(), state.clone());
    }
    #[cfg(feature = "moderation")]
    features::decision_audit::service::spawn_worker(
        workers,
        bot.inner().clone(),
        state.pool.clone(),
        Arc::clone(&state.config),
    )?;
    let profile_refresh_queue = spawn_profile_refresh_workers(
        workers,
        bot.inner().clone(),
        state.pool.clone(),
        Arc::clone(&state.config),
        #[cfg(feature = "moderation")]
        state.url_feed_snapshot.clone(),
    );
    #[cfg(feature = "moderation")]
    if state.config.new_user_audit_enabled {
        spawn_profile_refresh_intent_reconciler(
            workers,
            state.pool.clone(),
            Arc::clone(&state.config),
            state.url_feed_snapshot.clone(),
        );
    }
    features::spammer_avatar_embeddings::spawn_worker(
        workers,
        bot.inner().clone(),
        state.pool.clone(),
        Arc::clone(&state.config),
    );
    #[cfg(feature = "moderation")]
    if state.config.new_user_audit_enabled {
        features::new_user_audit::service::spawn_worker(
            workers,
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
            workers,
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
            workers,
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
            workers,
            bot.inner().clone(),
            state.pool.clone(),
            state.render_time.clone(),
        );
    }
    #[cfg(feature = "auto-comment")]
    if state.config.community.first_comment.enabled {
        features::first_comment::pipeline::spawn_worker(workers, bot.clone(), state.clone());
    }
    features::memory::service::spawn_post_history_worker(
        workers,
        state.pool.clone(),
        Arc::clone(&state.config),
    );
    features::chat_retrieval::spawn_embedding_worker(
        workers,
        state.pool.clone(),
        Arc::clone(&state.config),
    );
    #[cfg(feature = "voice")]
    features::voice::pipeline::spawn_transcription_worker(workers, bot.clone(), state.clone());
    #[cfg(feature = "public-mcp")]
    spawn_embedded_mcp_http(workers, &state).await?;
    Ok((state, profile_refresh_queue))
}

pub async fn run() -> anyhow::Result<()> {
    load_environment()?;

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
    let (state, profile_refresh_queue) = register_workers(
        &mut workers,
        &bot,
        state,
        #[cfg(feature = "ask")]
        bot_identity,
        #[cfg(feature = "spam-sync")]
        spam_reputation_store,
    )
    .await?;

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

/// Embedded public Streamable HTTP MCP under the worker supervisor's
/// lifecycle: bind failures abort startup (fail-fast, like the
/// decision-audit client construction), serve errors are fatal to the
/// supervisor, and graceful shutdown drains via the shared signal.
/// Enablement comes from the validated bot config; bind/path/hosts use
/// the same env contracts as the standalone binary.
#[cfg(feature = "public-mcp")]
async fn spawn_embedded_mcp_http(
    workers: &mut crate::features::jobs::worker::WorkerSupervisor,
    state: &AppState,
) -> anyhow::Result<()> {
    // Enablement is a policy decision: public HTTP stays off unless the
    // validated config enables it (scope itself is revalidated against
    // the catalog inside the MCP bootstrap before bind).
    let decision = crate::features::permissions::decide(
        crate::features::permissions::AuthenticatedSubject::McpAnonymous {
            surface: crate::features::permissions::McpSurface::HttpPublic,
        },
        crate::features::permissions::Action::McpPublicHttp,
        &crate::features::permissions::Resource::McpReadModel,
        &crate::features::permissions::Scope::DiscussionChat {
            chat_id: state.config.discussion_chat_id,
        },
        &crate::features::permissions::PolicyFacts {
            mcp_public_enabled: state.config.community.public_mcp.enabled,
            mcp_scope_matches: true,
            ..crate::features::permissions::PolicyFacts::default()
        },
    );
    if !decision.is_allow() {
        return Ok(());
    }
    let database_url = std::env::var(crate::mcp::bootstrap::DATABASE_URL_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("ASK_DATABASE_URL is not configured"))?;
    let manifest_path = std::env::var(crate::mcp::bootstrap::MANIFEST_PATH_ENV)
        .unwrap_or_else(|_| crate::mcp::rmcp_http::DEFAULT_MANIFEST_PATH.to_owned());
    let scope = state
        .config
        .mcp_read_scope_for_chat(state.config.discussion_chat_id)?;
    let bootstrap =
        crate::mcp::bootstrap::RmcpStdioConfig::new(database_url, manifest_path, scope)?;
    let (router, listener, local_addr, path) =
        crate::mcp::rmcp_http::build_embedded_server(bootstrap).await?;
    tracing::info!(bind = %local_addr, path = %path, "embedded public RMCP HTTP started");
    workers.spawn(
        crate::features::jobs::worker::WorkerId::PublicMcpHttp,
        move |mut shutdown| async move {
            let serve = axum::serve(listener, router).with_graceful_shutdown(async move {
                let _ = shutdown.changed().await;
            });
            if let Err(error) = serve.await {
                tracing::error!(%error, "embedded public RMCP HTTP server exited with error");
            }
        },
    );
    Ok(())
}
