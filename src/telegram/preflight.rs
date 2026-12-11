//! Startup preflight: Bot API capability checks and group-privacy
//! reconciliation policy. Extracted verbatim from the binary composition
//! root (`src/main.rs`); signatures and semantics are unchanged.

use teloxide::{
    payloads::SetMySettingsSetters,
    prelude::*,
    types::{BotFullInfo, ChatMemberKind},
};

use crate::config::Config;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrivacyPolicy {
    Observe,
    Reconcile,
    Strict,
}

impl PrivacyPolicy {
    pub fn from_env() -> anyhow::Result<Self> {
        match std::env::var("NEDOBOT_PRIVACY_MODE_POLICY") {
            Ok(value) => Self::parse(&value),
            Err(std::env::VarError::NotPresent) => Ok(Self::Observe),
            Err(_) => anyhow::bail!("NEDOBOT_PRIVACY_MODE_POLICY must be valid Unicode"),
        }
    }

    fn parse(value: &str) -> anyhow::Result<Self> {
        match value {
            "observe" => Ok(Self::Observe),
            "reconcile" => Ok(Self::Reconcile),
            "strict" => Ok(Self::Strict),
            _ => anyhow::bail!("NEDOBOT_PRIVACY_MODE_POLICY must be observe, reconcile or strict"),
        }
    }
}

pub(crate) fn privacy_mode_blocks_group_messages(privacy_disabled: bool, is_admin: bool) -> bool {
    !privacy_disabled && !is_admin
}

pub(crate) fn privacy_patch_required(
    policy: PrivacyPolicy,
    privacy_disabled: bool,
    non_admin_ingest_group: bool,
) -> bool {
    policy == PrivacyPolicy::Reconcile && !privacy_disabled && non_admin_ingest_group
}

pub(crate) async fn reconcile_group_privacy(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    mut me: BotFullInfo,
    policy: PrivacyPolicy,
    non_admin_ingest_group: bool,
) -> anyhow::Result<BotFullInfo> {
    if !privacy_patch_required(
        policy,
        me.can_read_all_group_messages,
        non_admin_ingest_group,
    ) {
        return Ok(me);
    }
    let expected_id = me.id;
    let deadline = std::time::Duration::from_secs(20);
    tokio::time::timeout(
        deadline,
        bot.set_my_settings()
            .can_read_all_group_messages(true)
            .send(),
    )
    .await
    .map_err(|_| anyhow::anyhow!("Telegram privacy update timed out; state is unknown"))?
    .map_err(|_| anyhow::anyhow!("Telegram privacy settings reconciliation failed"))?;
    me = tokio::time::timeout(deadline, bot.get_me().send())
        .await
        .map_err(|_| anyhow::anyhow!("Telegram privacy verification timed out"))?
        .map_err(|_| anyhow::anyhow!("cannot verify Telegram privacy settings after update"))?;
    anyhow::ensure!(
        me.id == expected_id && me.can_read_all_group_messages,
        "Telegram privacy settings reconciliation was not verified"
    );
    tracing::warn!(
        "Group Privacy disabled via setMySettings; existing groups may require manually removing and re-adding the bot"
    );
    Ok(me)
}

/// One startup snapshot per configured chat. This is diagnostic state, not
/// authorization for later moderation actions.
pub async fn preflight_bot_capabilities(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    config: &Config,
    policy: PrivacyPolicy,
) -> anyhow::Result<BotFullInfo> {
    let mut me = bot
        .get_me()
        .await
        .map_err(|_| anyhow::anyhow!("cannot verify Telegram bot identity with getMe"))?;
    let mut non_admin_ingest_group = false;
    let mut snapshots = Vec::new();

    for chat_id in config.managed_chat_ids() {
        let chat = bot
            .get_chat(ChatId(chat_id))
            .await
            .map_err(|_| anyhow::anyhow!("managed chat {chat_id} preflight failed"))?;
        anyhow::ensure!(
            chat.id.0 == chat_id,
            "managed chat {chat_id} returned a different identity"
        );
        let requires_delete = config.chat_allows(chat_id, |chat| {
            chat.moderation_delete_target_message || chat.moderation_delete_command_message
        });
        let requires_captcha = cfg!(feature = "moderation")
            && config.community.moderation.captcha_enabled
            && !config.community.moderation.captcha_dry_run
            && config.chat_allows(chat_id, |chat| chat.moderation);
        let cleanup = config.chat_allows(chat_id, |chat| chat.delete_join_leave_messages);
        let ephemeral_or_greetings = config.chat_by_id(chat_id).is_some_and(|chat| {
            chat.config.ephemeral_command_replies
                || chat
                    .config
                    .welcome_message
                    .as_deref()
                    .is_some_and(|message| !message.trim().is_empty())
                || chat
                    .config
                    .farewell_message
                    .as_deref()
                    .is_some_and(|message| !message.trim().is_empty())
        });
        let group = chat.is_group_chat();
        let channel = chat.is_channel();
        let ingest = config.chat_allows(chat_id, |chat| chat.ingest);
        let needs_member = group
            || channel
            || requires_delete
            || requires_captcha
            || cleanup
            || ephemeral_or_greetings;
        let member = if needs_member {
            match bot.get_chat_member(ChatId(chat_id), me.id).await {
                Ok(member) if member.user.id == me.id => Some(member.kind),
                Ok(_) | Err(_) => {
                    tracing::warn!(chat_id, "cannot verify Telegram bot membership");
                    None
                }
            }
        } else {
            None
        };
        let is_admin = member.as_ref().is_some_and(ChatMemberKind::is_privileged);
        let is_present = member.as_ref().is_some_and(ChatMemberKind::is_present);
        let can_delete = member
            .as_ref()
            .is_some_and(ChatMemberKind::can_delete_messages);
        let can_restrict = member
            .as_ref()
            .is_some_and(ChatMemberKind::can_restrict_members);
        if requires_delete && !can_delete {
            anyhow::bail!(
                "moderation message deletion is enabled for chat {chat_id}, but can_delete_messages is unavailable or unverified"
            );
        }
        if requires_captcha && !(can_delete && can_restrict) {
            anyhow::bail!(
                "moderation.captcha_enabled=true requires verified can_delete_messages and can_restrict_members in chat {chat_id}"
            );
        }
        if (group || channel) && !is_admin {
            tracing::warn!(
                chat_id,
                "reaction and chat_member updates require administrator privileges; unavailable or unverified"
            );
        }
        if cleanup && !can_delete {
            tracing::warn!(
                chat_id,
                "join/leave cleanup enabled without verified can_delete_messages"
            );
        }
        if ephemeral_or_greetings && !is_admin {
            tracing::warn!(
                chat_id,
                "ephemeral replies and member greetings require verified administrator privileges"
            );
        }
        if group && ingest && is_present && !is_admin {
            non_admin_ingest_group = true;
        }
        if group && !me.can_join_groups {
            tracing::warn!(
                chat_id,
                "bot cannot be added to groups; re-adding it to apply privacy changes may fail"
            );
        }
        snapshots.push((chat_id, group, channel, ingest, is_present, is_admin));
    }

    me = reconcile_group_privacy(bot, me, policy, non_admin_ingest_group).await?;

    for (chat_id, group, channel, ingest, is_present, is_admin) in snapshots {
        if !(ingest && (group || channel)) {
            continue;
        }
        if !is_present {
            if policy == PrivacyPolicy::Strict {
                anyhow::bail!("ingestion membership unavailable or unverified in chat {chat_id}");
            }
            tracing::error!(chat_id, "ingestion membership unavailable or unverified");
        } else if group
            && privacy_mode_blocks_group_messages(me.can_read_all_group_messages, is_admin)
        {
            if policy == PrivacyPolicy::Strict {
                anyhow::bail!("Group Privacy blocks ordinary ingestion in chat {chat_id}");
            }
            tracing::error!(
                chat_id,
                "Group Privacy blocks ordinary ingestion; disable it and re-add the bot, or grant administrator privileges"
            );
        } else if group && !is_admin {
            tracing::warn!(
                chat_id,
                "privacy flag permits group ingestion, but existing chat delivery is not verified"
            );
        }
    }

    tracing::info!(
        privacy_disabled = me.can_read_all_group_messages,
        can_join_groups = me.can_join_groups,
        supports_inline_queries = me.supports_inline_queries,
        needs_inline_query_location = me.needs_inline_query_location,
        can_connect_to_business = me.can_connect_to_business,
        supports_guest_queries = me.supports_guest_queries,
        supports_join_request_queries = me.supports_join_request_queries,
        has_topics_enabled = me.has_topics_enabled,
        allows_users_to_create_topics = me.allows_users_to_create_topics,
        has_topic_sidebar = me.has_topic_sidebar,
        can_manage_bots = me.can_manage_bots,
        has_main_web_app = me.has_main_web_app,
        active_username_count = me.active_usernames.as_ref().map_or(0, Vec::len),
        "observed Telegram BotFullInfo capabilities"
    );

    Ok(me)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn privacy_reconciliation_is_explicit_minimal_and_idempotent() {
        use PrivacyPolicy::{Observe, Reconcile, Strict};
        for (policy, disabled, needs_ingest, expected) in [
            (Observe, false, false, false),
            (Observe, false, true, false),
            (Observe, true, false, false),
            (Observe, true, true, false),
            (Strict, false, false, false),
            (Strict, false, true, false),
            (Strict, true, false, false),
            (Strict, true, true, false),
            (Reconcile, false, false, false),
            (Reconcile, false, true, true),
            (Reconcile, true, false, false),
            (Reconcile, true, true, false),
        ] {
            assert_eq!(
                privacy_patch_required(policy, disabled, needs_ingest),
                expected,
                "policy={policy:?} privacy_disabled={disabled} ingest={needs_ingest}"
            );
        }
        assert_eq!(
            PrivacyPolicy::parse("observe").unwrap(),
            PrivacyPolicy::Observe
        );
        assert!(PrivacyPolicy::parse("invalid").is_err());
    }

    #[tokio::test]
    async fn privacy_reconciliation_uses_minimal_patch_and_verifies_real_api_response() {
        use axum::{Json, Router, body::Bytes, extract::State, http::Uri, routing::post};
        use serde_json::{Value, json};
        use std::sync::{Arc, Mutex};
        use teloxide::{prelude::*, types::ParseMode};

        #[derive(Default)]
        struct Stub {
            calls: Vec<(String, Value)>,
            privacy_disabled: bool,
            ignore_update: bool,
        }

        async fn api(State(stub): State<Arc<Mutex<Stub>>>, uri: Uri, body: Bytes) -> Json<Value> {
            let method = uri.path().rsplit('/').next().unwrap().to_ascii_lowercase();
            let payload = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
            let mut stub = stub.lock().unwrap();
            stub.calls.push((method.clone(), payload.clone()));
            match method.as_str() {
                "getme" => Json(json!({"ok": true, "result": {
                    "id": 9001, "is_bot": true, "first_name": "Synthetic",
                    "can_join_groups": true,
                    "can_read_all_group_messages": stub.privacy_disabled,
                    "supports_inline_queries": false, "needs_inline_query_location": false,
                    "can_connect_to_business": false, "supports_guest_queries": false,
                    "supports_join_request_queries": false, "has_topics_enabled": false,
                    "allows_users_to_create_topics": false, "has_topic_sidebar": false,
                    "can_manage_bots": false, "has_main_web_app": false
                }})),
                "setmysettings" => {
                    assert_eq!(payload, json!({"can_read_all_group_messages": true}));
                    if !stub.ignore_update {
                        stub.privacy_disabled = true;
                    }
                    Json(json!({"ok": true, "result": true}))
                }
                _ => panic!("unexpected API method: {method}"),
            }
        }

        let stub = Arc::new(Mutex::new(Stub::default()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = Router::new().fallback(post(api)).with_state(stub.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let bot = Bot::new("fixture-token")
            .set_api_url(format!("http://{address}/").parse().unwrap())
            .parse_mode(ParseMode::Html);
        let me = bot.get_me().await.unwrap();
        assert!(me.username_opt().is_none());
        let observed = reconcile_group_privacy(&bot, me, PrivacyPolicy::Observe, true)
            .await
            .unwrap();
        assert!(!observed.can_read_all_group_messages);
        assert_eq!(stub.lock().unwrap().calls.len(), 1);

        let updated = reconcile_group_privacy(&bot, observed, PrivacyPolicy::Reconcile, true)
            .await
            .unwrap();
        assert!(updated.can_read_all_group_messages);
        let updated = reconcile_group_privacy(&bot, updated, PrivacyPolicy::Reconcile, true)
            .await
            .unwrap();
        assert!(updated.can_read_all_group_messages);
        {
            let mut state = stub.lock().unwrap();
            let methods: Vec<_> = state.calls.iter().map(|call| call.0.as_str()).collect();
            assert_eq!(methods, ["getme", "setmysettings", "getme"]);
            state.privacy_disabled = false;
            state.ignore_update = true;
        }

        let me = bot.get_me().await.unwrap();
        assert!(
            reconcile_group_privacy(&bot, me, PrivacyPolicy::Reconcile, true)
                .await
                .is_err()
        );
        server.abort();
    }

    #[test]
    fn privacy_mode_only_blocks_group_ingress_when_bot_is_not_admin() {
        assert!(privacy_mode_blocks_group_messages(false, false));
        assert!(!privacy_mode_blocks_group_messages(true, false));
        assert!(!privacy_mode_blocks_group_messages(false, true));
    }
}
