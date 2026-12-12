//! Centralized, transport-neutral authorization decisions.
//!
//! Authentication (who the subject is) is supplied by the transport today
//! (Telegram `from` fields) and by the future teloxide-auth in general;
//! this module owns only authorization (what a subject may do), never
//! identity proofing, and never widens existing rights.
//!
//! First migration slice: moderation callback decisions and `/notspam`.
//! The rules below reproduce the pre-existing matrices exactly, including
//! their deliberate asymmetries:
//! - configured reviewer/owner short-circuits the live chat-admin lookup
//!   (the adapter must not call Telegram when the first phase allows);
//! - report callbacks never accept reviewers, only owner or a live
//!   administrator of the discussion chat;
//! - spam-review live scope is the chat containing the review card, while
//!   report live scope is always the discussion chat (`Scope` keeps the
//!   two distinct so they cannot be confused);
//! - a failed live lookup is "evidence unavailable", mapped by each
//!   adapter to its historical user-visible text.
//!
//! Decision is fail-closed: `LiveAdminStatus::NotFetched` (adapter has not
//! fetched, or could not fetch, live evidence yet) denies with
//! `evidence_unavailable = true` unless a configured identity already
//! allowed the action in the first phase.
//!
//! Grants layer (designed, not yet implemented): per-kind opt-in grants
//! will arrive as facts populated from instance/chat configuration by
//! adapters, coordinated with the teloxide-auth subject contract
//! (teloxide-fork #603) so this module never grows a parallel identity
//! or grant store. Precedence to preserve when grants land: a grant
//! never substitutes live Telegram restrict rights for effect kinds
//! (`ManualModerationKind::requires_restrict_right` keeps requiring
//! actor + bot restrict rights); grants may only add actor-side
//! capability for non-effect kinds (warn/unwarn/read-log/review),
//! always within the decision `Scope` (instance/chat/topic) and
//! fail-closed when grant facts are absent. No grant storage is read
//! in this slice, and no access widens without that coordinated step.

/// Which MCP transport a call arrived over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpSurface {
    /// Local stdio child process (Ask subprocess fallback).
    StdioChild,
    /// Public Streamable HTTP (anonymous network caller).
    HttpPublic,
    /// In-process Ask calls via DI.
    #[default]
    InProcessAsk,
}

/// Who is asking. Supplied by the transport/authentication layer; this
/// module does not verify it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthenticatedSubject {
    /// A Telegram user (`from`), human or bot account.
    TelegramUser { user_id: i64, is_bot: bool },
    /// Anonymous group-as-channel sender (`sender_chat`, no `from`).
    TelegramAnonymousChat { chat_id: i64 },
    /// The bot itself acting as a service principal (workers, workers'
    /// automated moderation). Distinct from a bot *account* in `from`.
    BotSelf { user_id: i64 },
    /// An MCP transport caller. MCP surfaces authenticate by process /
    /// network configuration, not by a Telegram user; the transport is
    /// carried for audit, the read decision itself is scope-based.
    McpAnonymous { surface: McpSurface },
    /// No authenticated subject could be established.
    Missing,
}

impl AuthenticatedSubject {
    /// Telegram user id for user-like subjects, including the bot itself
    /// when it appears as `from` (current `/notspam` behavior: a bot
    /// actor reaches the same reviewer/owner/live-admin checks).
    pub fn telegram_user_id(self) -> Option<i64> {
        match self {
            Self::TelegramUser { user_id, .. } | Self::BotSelf { user_id } => Some(user_id),
            Self::TelegramAnonymousChat { .. } | Self::Missing | Self::McpAnonymous { .. } => None,
        }
    }
}

/// Granular manual-moderation command kind for authorization (point 5:
/// identity / Telegram rights / grants / scope stay separate; per-kind
/// grants layer on top of this later without changing decide()'s
/// current live-rights matrix).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManualModerationKind {
    Warn,
    Mute,
    Ban,
    Unmute,
    Unban,
    Unwarn,
    Undo,
    /// Read-only log queries (`/warns`, `/modlog`).
    ReadLog,
    /// `/channelops` manual confirmation (no Telegram effect, but
    /// historically gated on restrict rights).
    ConfirmChannelOperation,
}

impl ManualModerationKind {
    /// Mirrors the pre-migration per-kind gate exactly: restrict rights
    /// required for warn/mute/ban/unmute/unban/undo and channelops
    /// confirmation; not for unwarn or read-only log queries.
    pub fn requires_restrict_right(self) -> bool {
        matches!(
            self,
            Self::Warn
                | Self::Mute
                | Self::Ban
                | Self::Unmute
                | Self::Unban
                | Self::Undo
                | Self::ConfirmChannelOperation
        )
    }
}

/// What is being attempted. Variants are added per migrated surface; the
/// match in [`decide`] is exhaustive so new actions fail closed at
/// compile time until their rule exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Pressing a spam-review decision button.
    DecideSpamReview,
    /// Accepting or rejecting a user report via callback.
    DecideReport,
    /// Recording a not-spam label via `/notspam`.
    RecordNotSpam,
    /// Manual moderation command (granular per-kind action) requiring
    /// live actor/bot rights facts; restrict-right requirement derives
    /// from `kind` via `ManualModerationKind::requires_restrict_right`.
    ManualModerate { kind: ManualModerationKind },
    /// Private-DM gateway access (pre-invocation gate): private chat +
    /// gateway enabled + allowlist membership. Deliberately independent
    /// of `ask_enabled`, matching the historical computation.
    PrivateGatewayAccess,
    /// Group mention/reply gateway invocation in a managed chat.
    AskChatGateway,
    /// `/ask` command invocation (group chat or allowlisted private DM).
    AskCommand,
    /// `/forget` own-memory erasure (same predicate as `AskCommand`).
    ForgetMemory,
    /// `/chat_note` / `/user_note` write by a chat administrator/owner.
    WriteNote,
    /// Any canonical MCP read tool call (scope is the authorization).
    McpReadTool,
    /// Exposing the public HTTP MCP surface at startup.
    McpPublicHttp,
}

/// The object the action applies to. Identifiers only; loading the object
/// stays with the owning service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resource {
    SpamReviewRequest {
        id: i64,
    },
    Report {
        id: i64,
    },
    NotSpamTarget {
        chat_id: i64,
        user_id: i64,
    },
    /// A manual-moderation command invocation in a chat (batch scope is
    /// carried by `Scope`); target-level resources are checked by the
    /// moderation service after authorization.
    ManualModerationBatch,
    /// An Ask conversation surface in one chat (retrieval scope checks
    /// stay with the adapter, after authorization).
    AskConversation {
        chat_id: i64,
    },
    /// The reviewed MCP read model as a whole.
    McpReadModel,
}

/// Where the decision applies. The distinction between the chat holding a
/// review card and the configured discussion chat matters: live admin
/// evidence is fetched for exactly this scope by the adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Live evidence scope is this chat (e.g. the review card's chat).
    Chat { chat_id: i64 },
    /// Live evidence scope is the instance discussion (primary) chat.
    DiscussionChat { chat_id: i64 },
    /// No chat could be established (e.g. inaccessible callback message):
    /// only configured identities can allow.
    Unknown,
}

/// Result of a live Telegram membership lookup, as fetched by the adapter.
/// `NotFetched` is the fail-closed default before any lookup happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LiveAdminStatus {
    Admin,
    NotAdmin,
    /// Lookup was attempted but evidence is unavailable (API error).
    Unavailable,
    /// Lookup has not been performed (yet).
    #[default]
    NotFetched,
}

/// Ask-gateway facts, gathered by adapters from validated config and
/// the incoming message shape (no live Telegram calls).
#[derive(Debug, Clone, Copy, Default)]
pub struct AskFacts<'a> {
    pub enabled: bool,
    pub chat_allowed: bool,
    pub is_private: bool,
    pub private_gateway_enabled: bool,
    pub default_chat_resolves: bool,
    pub private_user_ids: &'a [i64],
    pub allow_chat_admins: bool,
}

/// Facts the policy is allowed to consult. Adapters gather live facts
/// lazily so the number/order of Telegram API calls is unchanged:
/// evaluate with `NotFetched`, and only fetch live evidence when the
/// first decision is a deny with `evidence_unavailable`.
#[derive(Debug, Clone, Copy, Default)]
pub struct PolicyFacts<'a> {
    /// First configured owner (`[telegram].owners[0]` semantics in
    /// `Config`); `None` when no owner is configured.
    pub owner_id: Option<i64>,
    /// Configured moderation reviewers. Ignored by actions whose
    /// historical rule never accepted reviewers (report decisions).
    pub reviewer_ids: &'a [i64],
    pub live_admin: LiveAdminStatus,
    /// Live actor membership facts for manual moderation (fetched lazily
    /// by the adapter; defaults are the fail-closed values).
    pub actor_privileged: bool,
    pub actor_can_restrict: bool,
    pub bot_can_restrict: bool,
    pub ask: AskFacts<'a>,
    /// MCP facts: catalog scope still equals the runtime scope the API
    /// was constructed with (checked at construction and rechecked by
    /// adapters through `ChatReadApi::scope_matches_catalog`).
    pub mcp_scope_matches: bool,
    pub mcp_public_enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenyReason {
    /// Action requires a configured reviewer/owner or a live chat admin.
    NotReviewerOrChatAdmin,
    /// Action requires the owner or a live discussion-chat admin.
    NotChatAdmin,
    /// Anonymous or missing subject can never act.
    AnonymousOrMissingActor,
    /// Non-positive user id is not a real Telegram principal.
    InvalidActorId,
    /// Actor is not a privileged (creator/admin) member of the chat.
    NotPrivileged,
    /// Action requires restrict rights the actor does not hold.
    MissingActorRestrictRight,
    /// Action requires restrict rights the bot itself does not hold.
    MissingBotRestrictRight,
    /// Subject is not on the private Ask allowlist / gateway disabled.
    NotPrivateAskUser,
    /// Ask is disabled or the chat does not allow it.
    AskDisabledOrChatNotAllowed,
    /// MCP catalog scope no longer matches the runtime scope.
    McpScopeMismatch,
    /// Public HTTP MCP surface is not enabled by configuration.
    McpPublicDisabled,
    /// Subject kind cannot use this action's surface (e.g. a Telegram
    /// user subject on an MCP-transport action).
    SubjectKindMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    Deny {
        reason: DenyReason,
        /// True when live evidence was unavailable/not fetched, as
        /// opposed to verified absence of rights. Adapters map this to
        /// their historical "could not verify rights" reply.
        evidence_unavailable: bool,
    },
}

impl PolicyDecision {
    pub fn is_allow(self) -> bool {
        matches!(self, Self::Allow)
    }

    pub fn evidence_unavailable(self) -> bool {
        matches!(
            self,
            Self::Deny {
                evidence_unavailable: true,
                ..
            }
        )
    }
}

fn deny(reason: DenyReason, live: LiveAdminStatus) -> PolicyDecision {
    PolicyDecision::Deny {
        reason,
        evidence_unavailable: matches!(
            live,
            LiveAdminStatus::Unavailable | LiveAdminStatus::NotFetched
        ),
    }
}

/// Decide one action. `resource`/`scope` do not alter today's rules for
/// the migrated actions (scope selects where the adapter fetches live
/// evidence); they are part of the contract so future per-resource rules
/// cannot leak across surfaces, and tests pin the current uniformity.
pub fn decide(
    subject: AuthenticatedSubject,
    action: Action,
    _resource: &Resource,
    _scope: &Scope,
    facts: &PolicyFacts<'_>,
) -> PolicyDecision {
    // MCP subjects skip the Telegram-user pre-checks below: their
    // authorization is scope/configuration based, decided in the MCP arms.
    if let AuthenticatedSubject::McpAnonymous { .. } = subject {
        return match action {
            Action::McpReadTool => {
                if facts.mcp_scope_matches {
                    PolicyDecision::Allow
                } else {
                    PolicyDecision::Deny {
                        reason: DenyReason::McpScopeMismatch,
                        evidence_unavailable: false,
                    }
                }
            }
            Action::McpPublicHttp => {
                if !facts.mcp_public_enabled {
                    PolicyDecision::Deny {
                        reason: DenyReason::McpPublicDisabled,
                        evidence_unavailable: false,
                    }
                } else if facts.mcp_scope_matches {
                    PolicyDecision::Allow
                } else {
                    PolicyDecision::Deny {
                        reason: DenyReason::McpScopeMismatch,
                        evidence_unavailable: false,
                    }
                }
            }
            _ => PolicyDecision::Deny {
                reason: DenyReason::AnonymousOrMissingActor,
                evidence_unavailable: false,
            },
        };
    }
    let user_id = match subject {
        AuthenticatedSubject::TelegramUser { user_id, .. }
        | AuthenticatedSubject::BotSelf { user_id } => user_id,
        AuthenticatedSubject::TelegramAnonymousChat { .. }
        | AuthenticatedSubject::Missing
        | AuthenticatedSubject::McpAnonymous { .. } => {
            return PolicyDecision::Deny {
                reason: DenyReason::AnonymousOrMissingActor,
                evidence_unavailable: false,
            };
        }
    };
    if user_id <= 0 {
        return PolicyDecision::Deny {
            reason: DenyReason::InvalidActorId,
            evidence_unavailable: false,
        };
    }
    let is_owner = facts.owner_id == Some(user_id);
    match action {
        Action::DecideSpamReview | Action::RecordNotSpam => {
            if is_owner || facts.reviewer_ids.contains(&user_id) {
                return PolicyDecision::Allow;
            }
            match facts.live_admin {
                LiveAdminStatus::Admin => PolicyDecision::Allow,
                _ => deny(DenyReason::NotReviewerOrChatAdmin, facts.live_admin),
            }
        }
        Action::DecideReport => {
            if is_owner {
                return PolicyDecision::Allow;
            }
            match facts.live_admin {
                LiveAdminStatus::Admin => PolicyDecision::Allow,
                _ => deny(DenyReason::NotChatAdmin, facts.live_admin),
            }
        }
        Action::ManualModerate { kind } => {
            let requires_restrict_right = kind.requires_restrict_right();
            // Owner/reviewer status deliberately does not bypass live
            // rights for manual moderation (pre-existing rule).
            if !facts.actor_privileged {
                PolicyDecision::Deny {
                    reason: DenyReason::NotPrivileged,
                    evidence_unavailable: false,
                }
            } else if requires_restrict_right && !facts.actor_can_restrict {
                PolicyDecision::Deny {
                    reason: DenyReason::MissingActorRestrictRight,
                    evidence_unavailable: false,
                }
            } else if requires_restrict_right && !facts.bot_can_restrict {
                // Adapters treat this reason as "bot rights not fetched
                // yet" in their first phase and fetch before re-deciding.
                PolicyDecision::Deny {
                    reason: DenyReason::MissingBotRestrictRight,
                    evidence_unavailable: false,
                }
            } else {
                PolicyDecision::Allow
            }
        }
        Action::PrivateGatewayAccess => {
            let ask = &facts.ask;
            let allowed = ask.is_private
                && ask.private_gateway_enabled
                && ask.private_user_ids.contains(&user_id);
            if allowed {
                PolicyDecision::Allow
            } else {
                deny(DenyReason::NotPrivateAskUser, facts.live_admin)
            }
        }
        Action::AskChatGateway => {
            let ask = &facts.ask;
            if ask.enabled && !ask.is_private && ask.chat_allowed {
                PolicyDecision::Allow
            } else {
                deny(DenyReason::AskDisabledOrChatNotAllowed, facts.live_admin)
            }
        }
        Action::AskCommand | Action::ForgetMemory => {
            let ask = &facts.ask;
            // Historical divergence pinned on purpose: the command path
            // does not consult `private_gateway_enabled` (only the
            // gateway-message path above does).
            let allowed = ask.enabled
                && (ask.chat_allowed
                    || (ask.is_private
                        && ask.default_chat_resolves
                        && ask.private_user_ids.contains(&user_id)));
            if allowed {
                PolicyDecision::Allow
            } else {
                deny(DenyReason::AskDisabledOrChatNotAllowed, facts.live_admin)
            }
        }
        Action::WriteNote => {
            if is_owner {
                return PolicyDecision::Allow;
            }
            if !facts.ask.allow_chat_admins {
                // Definitive denial, not missing evidence: adapters must
                // not fetch live rights when chat admins are not allowed.
                return PolicyDecision::Deny {
                    reason: DenyReason::NotChatAdmin,
                    evidence_unavailable: false,
                };
            }
            match facts.live_admin {
                LiveAdminStatus::Admin => PolicyDecision::Allow,
                _ => deny(DenyReason::NotChatAdmin, facts.live_admin),
            }
        }
        // MCP actions are transport-scoped: only McpAnonymous subjects
        // (handled by the early return above) may use them. A Telegram
        // subject here is an adapter bug, denied fail-closed.
        Action::McpReadTool | Action::McpPublicHttp => PolicyDecision::Deny {
            reason: DenyReason::SubjectKindMismatch,
            evidence_unavailable: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: i64 = 100;
    const REVIEWER: i64 = 200;
    const ADMIN: i64 = 300;
    const MEMBER: i64 = 400;

    fn facts(live: LiveAdminStatus) -> PolicyFacts<'static> {
        PolicyFacts {
            owner_id: Some(OWNER),
            reviewer_ids: &[REVIEWER],
            live_admin: live,
            actor_privileged: false,
            actor_can_restrict: false,
            bot_can_restrict: false,
            mcp_scope_matches: false,
            mcp_public_enabled: false,
            ask: AskFacts::default(),
        }
    }

    fn manual_facts(
        privileged: bool,
        actor_restrict: bool,
        bot_restrict: bool,
    ) -> PolicyFacts<'static> {
        PolicyFacts {
            actor_privileged: privileged,
            actor_can_restrict: actor_restrict,
            bot_can_restrict: bot_restrict,
            mcp_scope_matches: false,
            mcp_public_enabled: false,
            ..facts(LiveAdminStatus::NotFetched)
        }
    }

    fn user(id: i64) -> AuthenticatedSubject {
        AuthenticatedSubject::TelegramUser {
            user_id: id,
            is_bot: false,
        }
    }

    fn decide_report(subject: AuthenticatedSubject, live: LiveAdminStatus) -> PolicyDecision {
        decide(
            subject,
            Action::DecideReport,
            &Resource::Report { id: 1 },
            &Scope::DiscussionChat { chat_id: -100 },
            &facts(live),
        )
    }

    fn decide_review(subject: AuthenticatedSubject, live: LiveAdminStatus) -> PolicyDecision {
        decide(
            subject,
            Action::DecideSpamReview,
            &Resource::SpamReviewRequest { id: 1 },
            &Scope::Chat { chat_id: -200 },
            &facts(live),
        )
    }

    #[test]
    fn configured_reviewer_and_owner_allow_without_live_evidence() {
        // First phase: live lookup must not be required (adapter skips it).
        for live in [LiveAdminStatus::NotFetched, LiveAdminStatus::Unavailable] {
            assert_eq!(decide_review(user(REVIEWER), live), PolicyDecision::Allow);
            assert_eq!(decide_review(user(OWNER), live), PolicyDecision::Allow);
        }
    }

    #[test]
    fn spam_review_allows_live_admin_and_denies_member() {
        assert_eq!(
            decide_review(user(ADMIN), LiveAdminStatus::Admin),
            PolicyDecision::Allow
        );
        assert_eq!(
            decide_review(user(MEMBER), LiveAdminStatus::NotAdmin),
            PolicyDecision::Deny {
                reason: DenyReason::NotReviewerOrChatAdmin,
                evidence_unavailable: false,
            }
        );
    }

    #[test]
    fn spam_review_fails_closed_without_evidence() {
        for live in [LiveAdminStatus::Unavailable, LiveAdminStatus::NotFetched] {
            let decision = decide_review(user(MEMBER), live);
            assert!(!decision.is_allow(), "{live:?}");
            assert!(decision.evidence_unavailable(), "{live:?}");
        }
    }

    #[test]
    fn report_decision_ignores_reviewers() {
        // Reviewers are not report deciders: live evidence decides.
        assert_eq!(
            decide_report(user(REVIEWER), LiveAdminStatus::NotAdmin),
            PolicyDecision::Deny {
                reason: DenyReason::NotChatAdmin,
                evidence_unavailable: false,
            }
        );
        assert_eq!(
            decide_report(user(REVIEWER), LiveAdminStatus::Admin),
            PolicyDecision::Allow
        );
        // Owner short-circuits live evidence exactly as before.
        assert_eq!(
            decide_report(user(OWNER), LiveAdminStatus::NotFetched),
            PolicyDecision::Allow
        );
        assert!(decide_report(user(MEMBER), LiveAdminStatus::Unavailable).evidence_unavailable());
    }

    #[test]
    fn anonymous_missing_and_invalid_actors_never_allow() {
        for subject in [
            AuthenticatedSubject::TelegramAnonymousChat { chat_id: -100 },
            AuthenticatedSubject::Missing,
            user(0),
            user(-5),
        ] {
            let decision = decide_review(subject, LiveAdminStatus::Admin);
            assert!(!decision.is_allow(), "{subject:?}");
        }
        match decide_review(AuthenticatedSubject::Missing, LiveAdminStatus::Admin) {
            PolicyDecision::Deny { reason, .. } => {
                assert_eq!(reason, DenyReason::AnonymousOrMissingActor)
            }
            PolicyDecision::Allow => panic!("missing subject must deny"),
        }
    }

    #[test]
    fn bot_self_follows_the_same_configured_and_live_rules() {
        // Characterization pin: a bot actor (`from.is_bot` / BotSelf)
        // currently reaches the same checks as a human for these actions.
        let bot = AuthenticatedSubject::BotSelf { user_id: ADMIN };
        assert_eq!(
            decide_review(bot, LiveAdminStatus::Admin),
            PolicyDecision::Allow
        );
        assert_eq!(
            decide_review(
                AuthenticatedSubject::BotSelf { user_id: REVIEWER },
                LiveAdminStatus::NotFetched
            ),
            PolicyDecision::Allow
        );
        assert_eq!(
            decide_review(
                AuthenticatedSubject::TelegramUser {
                    user_id: ADMIN,
                    is_bot: true
                },
                LiveAdminStatus::Admin
            ),
            PolicyDecision::Allow
        );
    }

    #[test]
    fn manual_moderation_matrix_matches_legacy_actor_gate() {
        // The pre-migration authorize_actor matrix, re-pinned on decide():
        // privileged && (!requires_restrict || (actor_restrict && bot_restrict)).
        let decide_manual =
            |privileged: bool, actor_restrict: bool, bot_restrict: bool, requires: bool| {
                decide(
                    user(ADMIN),
                    Action::ManualModerate {
                        kind: if requires {
                            ManualModerationKind::Ban
                        } else {
                            ManualModerationKind::Unwarn
                        },
                    },
                    &Resource::ManualModerationBatch,
                    &Scope::Chat { chat_id: -100 },
                    &manual_facts(privileged, actor_restrict, bot_restrict),
                )
            };
        assert!(!decide_manual(false, true, true, true).is_allow());
        assert!(!decide_manual(true, false, true, true).is_allow());
        assert!(!decide_manual(true, true, false, true).is_allow());
        assert!(decide_manual(true, true, true, true).is_allow());
        assert!(decide_manual(true, false, false, false).is_allow());
        // Exhaustive 16-combination matrix (the algebraic pin above names
        // the five historical cases; this loop proves the rest).
        for privileged in [false, true] {
            for actor_restrict in [false, true] {
                for bot_restrict in [false, true] {
                    for requires in [false, true] {
                        let expected =
                            privileged && (!requires || (actor_restrict && bot_restrict));
                        assert_eq!(
                            decide_manual(privileged, actor_restrict, bot_restrict, requires)
                                .is_allow(),
                            expected,
                            "privileged={privileged} actor_restrict={actor_restrict} bot_restrict={bot_restrict} requires={requires}"
                        );
                    }
                }
            }
        }
        // Owner status does not bypass live rights for manual actions.
        let owner_decision = decide(
            user(OWNER),
            Action::ManualModerate {
                kind: ManualModerationKind::Ban,
            },
            &Resource::ManualModerationBatch,
            &Scope::Chat { chat_id: -100 },
            &manual_facts(false, false, false),
        );
        assert!(!owner_decision.is_allow());
        // Distinct deny reasons for adapter-phase signalling.
        assert_eq!(
            decide_manual(false, true, true, true),
            PolicyDecision::Deny {
                reason: DenyReason::NotPrivileged,
                evidence_unavailable: false,
            }
        );
        assert_eq!(
            decide_manual(true, false, true, true),
            PolicyDecision::Deny {
                reason: DenyReason::MissingActorRestrictRight,
                evidence_unavailable: false,
            }
        );
        assert_eq!(
            decide_manual(true, true, false, true),
            PolicyDecision::Deny {
                reason: DenyReason::MissingBotRestrictRight,
                evidence_unavailable: false,
            }
        );
    }

    #[test]
    fn manual_kind_restrict_requirements_match_legacy_mapping() {
        for (kind, expected) in [
            (ManualModerationKind::Warn, true),
            (ManualModerationKind::Mute, true),
            (ManualModerationKind::Ban, true),
            (ManualModerationKind::Unmute, true),
            (ManualModerationKind::Unban, true),
            (ManualModerationKind::Undo, true),
            (ManualModerationKind::ConfirmChannelOperation, true),
            (ManualModerationKind::Unwarn, false),
            (ManualModerationKind::ReadLog, false),
        ] {
            assert_eq!(kind.requires_restrict_right(), expected, "{kind:?}");
            // Behavioral spot-check through decide(): non-restrict kinds
            // allow a privileged actor without restrict rights; restrict
            // kinds deny the same facts.
            let privileged_no_restrict = PolicyFacts {
                actor_privileged: true,
                ..manual_facts(true, false, false)
            };
            let allowed = decide(
                user(ADMIN),
                Action::ManualModerate { kind },
                &Resource::ManualModerationBatch,
                &Scope::Chat { chat_id: -100 },
                &privileged_no_restrict,
            )
            .is_allow();
            assert_eq!(allowed, !expected, "{kind:?}");
        }
    }

    fn ask_facts(ask: AskFacts<'static>) -> PolicyFacts<'static> {
        PolicyFacts {
            owner_id: Some(OWNER),
            reviewer_ids: &[],
            live_admin: LiveAdminStatus::NotFetched,
            actor_privileged: false,
            actor_can_restrict: false,
            bot_can_restrict: false,
            mcp_scope_matches: false,
            mcp_public_enabled: false,
            ask,
        }
    }

    fn ask_decide(
        subject: AuthenticatedSubject,
        action: Action,
        ask: AskFacts<'static>,
    ) -> PolicyDecision {
        decide(
            subject,
            action,
            &Resource::AskConversation { chat_id: -100 },
            &Scope::Chat { chat_id: -100 },
            &ask_facts(ask),
        )
    }

    const PRIVATE_USER: i64 = 500;

    #[test]
    fn private_gateway_access_ignores_enabled_flag() {
        // Historical computation: private + gateway enabled + allowlist,
        // independent of ask_enabled/chat flags.
        let base = AskFacts {
            enabled: false,
            chat_allowed: false,
            is_private: true,
            private_gateway_enabled: true,
            default_chat_resolves: false,
            private_user_ids: &[PRIVATE_USER],
            allow_chat_admins: false,
        };
        assert_eq!(
            ask_decide(user(PRIVATE_USER), Action::PrivateGatewayAccess, base),
            PolicyDecision::Allow
        );
        assert!(
            !ask_decide(
                user(PRIVATE_USER),
                Action::PrivateGatewayAccess,
                AskFacts {
                    private_gateway_enabled: false,
                    ..base
                },
            )
            .is_allow()
        );
        assert!(!ask_decide(user(MEMBER), Action::PrivateGatewayAccess, base).is_allow());
        assert!(
            !ask_decide(
                user(PRIVATE_USER),
                Action::PrivateGatewayAccess,
                AskFacts {
                    is_private: false,
                    ..base
                },
            )
            .is_allow()
        );
    }

    #[test]
    fn ask_chat_gateway_requires_enabled_and_chat_flag_in_group() {
        let group = AskFacts {
            enabled: true,
            chat_allowed: true,
            is_private: false,
            ..AskFacts::default()
        };
        assert_eq!(
            ask_decide(user(MEMBER), Action::AskChatGateway, group),
            PolicyDecision::Allow
        );
        for ask in [
            AskFacts {
                enabled: false,
                ..group
            },
            AskFacts {
                chat_allowed: false,
                ..group
            },
            AskFacts {
                is_private: true,
                ..group
            },
        ] {
            assert!(
                !ask_decide(user(MEMBER), Action::AskChatGateway, ask).is_allow(),
                "{ask:?}"
            );
        }
    }

    #[test]
    fn ask_command_and_forget_ignore_the_gateway_flag() {
        // Pinned historical divergence: command/forget check the private
        // allowlist + resolvable default chat, NOT private_gateway_enabled.
        let private_ok = AskFacts {
            enabled: true,
            chat_allowed: false,
            is_private: true,
            private_gateway_enabled: false,
            default_chat_resolves: true,
            private_user_ids: &[PRIVATE_USER],
            allow_chat_admins: false,
        };
        for action in [Action::AskCommand, Action::ForgetMemory] {
            assert_eq!(
                ask_decide(user(PRIVATE_USER), action, private_ok),
                PolicyDecision::Allow,
                "{action:?}"
            );
            assert!(
                !ask_decide(
                    user(PRIVATE_USER),
                    action,
                    AskFacts {
                        default_chat_resolves: false,
                        ..private_ok
                    },
                )
                .is_allow(),
                "{action:?} without default chat must deny"
            );
            assert!(
                !ask_decide(
                    user(PRIVATE_USER),
                    action,
                    AskFacts {
                        enabled: false,
                        ..private_ok
                    },
                )
                .is_allow(),
                "{action:?} disabled must deny"
            );
        }
        // Group chat path needs no allowlist/default chat.
        let group = AskFacts {
            enabled: true,
            chat_allowed: true,
            is_private: false,
            ..AskFacts::default()
        };
        assert_eq!(
            ask_decide(user(MEMBER), Action::AskCommand, group),
            PolicyDecision::Allow
        );
    }

    #[test]
    fn write_note_owner_bypasses_live_but_admins_need_the_flag() {
        let allow_admins = AskFacts {
            allow_chat_admins: true,
            ..AskFacts::default()
        };
        let deny_admins = AskFacts::default();
        let resource = Resource::AskConversation { chat_id: -100 };
        let scope = Scope::Chat { chat_id: -100 };
        let decide_note =
            |subject: AuthenticatedSubject, live: LiveAdminStatus, ask: AskFacts<'static>| {
                decide(
                    subject,
                    Action::WriteNote,
                    &resource,
                    &scope,
                    &PolicyFacts {
                        live_admin: live,
                        ask,
                        ..ask_facts(ask)
                    },
                )
            };
        // Owner: no live fetch needed (first phase allows).
        assert_eq!(
            decide_note(user(OWNER), LiveAdminStatus::NotFetched, allow_admins),
            PolicyDecision::Allow
        );
        // Live privileged admin with flag on.
        assert_eq!(
            decide_note(user(ADMIN), LiveAdminStatus::Admin, allow_admins),
            PolicyDecision::Allow
        );
        // Flag off: even a live admin is denied.
        assert!(!decide_note(user(ADMIN), LiveAdminStatus::Admin, deny_admins).is_allow());
        // Flag on but not fetched/unavailable: fail-closed evidence deny.
        for live in [LiveAdminStatus::NotFetched, LiveAdminStatus::Unavailable] {
            let decision = decide_note(user(ADMIN), live, allow_admins);
            assert!(!decision.is_allow());
            assert!(decision.evidence_unavailable(), "{live:?}");
        }
        // Member denied without evidence flag.
        assert_eq!(
            decide_note(user(MEMBER), LiveAdminStatus::NotAdmin, allow_admins),
            PolicyDecision::Deny {
                reason: DenyReason::NotChatAdmin,
                evidence_unavailable: false,
            }
        );
    }

    #[test]
    fn property_reviewer_membership_monotonically_allows() {
        use proptest::{
            prelude::*,
            test_runner::{Config, RngSeed, TestRunner},
        };

        let seed = std::env::var("NEDOBOT_PROPTEST_SEED")
            .map(|value| {
                value
                    .parse::<u64>()
                    .expect("NEDOBOT_PROPTEST_SEED must be an unsigned integer")
            })
            .unwrap_or(0x01_02_03_04_05_06_07_08);
        let mut runner = TestRunner::new(Config {
            cases: 256,
            rng_seed: RngSeed::Fixed(seed),
            failure_persistence: None,
            ..Config::default()
        });
        runner
            .run(
                &(
                    1_i64..=i64::MAX,
                    0_usize..4,
                    proptest::arbitrary::any::<bool>(),
                ),
                |(user_id, live_index, is_bot)| {
                    let live = match live_index {
                        0 => LiveAdminStatus::NotAdmin,
                        1 => LiveAdminStatus::Unavailable,
                        2 => LiveAdminStatus::NotFetched,
                        _ => LiveAdminStatus::Admin,
                    };
                    let subject = if is_bot {
                        AuthenticatedSubject::BotSelf { user_id }
                    } else {
                        AuthenticatedSubject::TelegramUser { user_id, is_bot }
                    };
                    let without = PolicyFacts {
                        owner_id: None,
                        reviewer_ids: &[],
                        live_admin: live,
                        ..PolicyFacts::default()
                    };
                    let before = decide(
                        subject,
                        Action::DecideSpamReview,
                        &Resource::SpamReviewRequest { id: 1 },
                        &Scope::Chat { chat_id: -100 },
                        &without,
                    );
                    // Monotonicity: without reviewer only live-admin
                    // evidence allows; with the reviewer always allows.
                    prop_assert_eq!(before.is_allow(), live == LiveAdminStatus::Admin);
                    let reviewers = [user_id];
                    let with_reviewer = PolicyFacts {
                        reviewer_ids: &reviewers,
                        ..without
                    };
                    let after = decide(
                        subject,
                        Action::DecideSpamReview,
                        &Resource::SpamReviewRequest { id: 1 },
                        &Scope::Chat { chat_id: -100 },
                        &with_reviewer,
                    );
                    prop_assert_eq!(after, PolicyDecision::Allow);
                    Ok(())
                },
            )
            .expect("reviewer monotonicity property");
    }

    #[test]
    fn property_non_user_subjects_and_invalid_ids_always_deny() {
        use proptest::{
            prelude::*,
            test_runner::{Config, RngSeed, TestRunner},
        };

        let seed = std::env::var("NEDOBOT_PROPTEST_SEED")
            .map(|value| {
                value
                    .parse::<u64>()
                    .expect("NEDOBOT_PROPTEST_SEED must be an unsigned integer")
            })
            .unwrap_or(0x01_02_03_04_05_06_07_08);
        let mut runner = TestRunner::new(Config {
            cases: 256,
            rng_seed: RngSeed::Fixed(seed),
            failure_persistence: None,
            ..Config::default()
        });
        let actions = [
            Action::DecideSpamReview,
            Action::DecideReport,
            Action::RecordNotSpam,
            Action::ManualModerate {
                kind: ManualModerationKind::Ban,
            },
            Action::ManualModerate {
                kind: ManualModerationKind::Unwarn,
            },
            Action::PrivateGatewayAccess,
            Action::AskChatGateway,
            Action::AskCommand,
            Action::ForgetMemory,
            Action::WriteNote,
            Action::McpReadTool,
            Action::McpPublicHttp,
        ];
        runner
            .run(
                &(
                    prop_oneof![
                        Just(AuthenticatedSubject::Missing),
                        (any::<i64>()).prop_map(|chat_id| {
                            AuthenticatedSubject::TelegramAnonymousChat { chat_id }
                        }),
                        (i64::MIN..=0).prop_map(|user_id| {
                            AuthenticatedSubject::TelegramUser {
                                user_id,
                                is_bot: false,
                            }
                        }),
                        (i64::MIN..=0).prop_map(|user_id| {
                            AuthenticatedSubject::TelegramUser {
                                user_id,
                                is_bot: true,
                            }
                        }),
                        (i64::MIN..=0)
                            .prop_map(|user_id| { AuthenticatedSubject::BotSelf { user_id } }),
                    ],
                    any::<bool>(),
                    any::<bool>(),
                    any::<bool>(),
                    any::<bool>(),
                    any::<bool>(),
                    any::<bool>(),
                    proptest::collection::vec(1_i64..=i64::MAX, 0..4),
                ),
                |(
                    subject,
                    privileged,
                    actor_restrict,
                    bot_restrict,
                    enabled,
                    chat_allowed,
                    allow_admins,
                    private_ids,
                )| {
                    let facts = PolicyFacts {
                        owner_id: Some(1),
                        reviewer_ids: &[1],
                        live_admin: LiveAdminStatus::Admin,
                        actor_privileged: privileged,
                        actor_can_restrict: actor_restrict,
                        bot_can_restrict: bot_restrict,
                        mcp_scope_matches: false,
                        mcp_public_enabled: false,
                        ask: AskFacts {
                            enabled,
                            chat_allowed,
                            is_private: true,
                            private_gateway_enabled: true,
                            default_chat_resolves: true,
                            private_user_ids: &private_ids,
                            allow_chat_admins: allow_admins,
                        },
                    };
                    for action in actions {
                        let decision = decide(
                            subject,
                            action,
                            &Resource::AskConversation { chat_id: -100 },
                            &Scope::Chat { chat_id: -100 },
                            &facts,
                        );
                        prop_assert!(!decision.is_allow(), "{action:?} must deny for {subject:?}");
                    }
                    Ok(())
                },
            )
            .expect("fail-closed property");
    }

    #[test]
    fn mcp_read_tool_allows_only_matching_scope_for_mcp_subjects() {
        let subject = AuthenticatedSubject::McpAnonymous {
            surface: McpSurface::InProcessAsk,
        };
        let allow_facts = PolicyFacts {
            mcp_scope_matches: true,
            ..PolicyFacts::default()
        };
        let deny_facts = PolicyFacts::default();
        assert_eq!(
            decide(
                subject,
                Action::McpReadTool,
                &Resource::McpReadModel,
                &Scope::DiscussionChat { chat_id: -100 },
                &allow_facts,
            ),
            PolicyDecision::Allow
        );
        assert_eq!(
            decide(
                subject,
                Action::McpReadTool,
                &Resource::McpReadModel,
                &Scope::DiscussionChat { chat_id: -100 },
                &deny_facts,
            ),
            PolicyDecision::Deny {
                reason: DenyReason::McpScopeMismatch,
                evidence_unavailable: false,
            }
        );
        // MCP subjects can never take Telegram-only actions.
        for action in [
            Action::DecideSpamReview,
            Action::AskCommand,
            Action::ManualModerate {
                kind: ManualModerationKind::Ban,
            },
        ] {
            assert!(
                !decide(
                    subject,
                    action,
                    &Resource::McpReadModel,
                    &Scope::DiscussionChat { chat_id: -100 },
                    &allow_facts,
                )
                .is_allow(),
                "{action:?}"
            );
        }
    }

    #[test]
    fn telegram_subjects_cannot_use_mcp_actions() {
        let facts = PolicyFacts {
            mcp_scope_matches: true,
            mcp_public_enabled: true,
            ..PolicyFacts::default()
        };
        for subject in [
            user(ADMIN),
            AuthenticatedSubject::BotSelf { user_id: ADMIN },
        ] {
            for action in [Action::McpReadTool, Action::McpPublicHttp] {
                assert_eq!(
                    decide(
                        subject,
                        action,
                        &Resource::McpReadModel,
                        &Scope::DiscussionChat { chat_id: -100 },
                        &facts,
                    ),
                    PolicyDecision::Deny {
                        reason: DenyReason::SubjectKindMismatch,
                        evidence_unavailable: false,
                    },
                    "{action:?} for {subject:?}"
                );
            }
        }
    }

    #[test]
    fn mcp_public_http_requires_enabled_and_matching_scope() {
        let subject = AuthenticatedSubject::McpAnonymous {
            surface: McpSurface::HttpPublic,
        };
        let decide_http = |public_enabled: bool, scope_matches: bool| {
            decide(
                subject,
                Action::McpPublicHttp,
                &Resource::McpReadModel,
                &Scope::DiscussionChat { chat_id: -100 },
                &PolicyFacts {
                    mcp_public_enabled: public_enabled,
                    mcp_scope_matches: scope_matches,
                    ..PolicyFacts::default()
                },
            )
        };
        assert_eq!(decide_http(true, true), PolicyDecision::Allow);
        assert_eq!(
            decide_http(false, true),
            PolicyDecision::Deny {
                reason: DenyReason::McpPublicDisabled,
                evidence_unavailable: false,
            }
        );
        assert_eq!(
            decide_http(true, false),
            PolicyDecision::Deny {
                reason: DenyReason::McpScopeMismatch,
                evidence_unavailable: false,
            }
        );
        // Public-disabled is reported before scope mismatch.
        assert_eq!(
            decide_http(false, false),
            PolicyDecision::Deny {
                reason: DenyReason::McpPublicDisabled,
                evidence_unavailable: false,
            }
        );
    }

    #[test]
    fn notspam_uses_the_spam_review_rule() {
        let decision = decide(
            user(MEMBER),
            Action::RecordNotSpam,
            &Resource::NotSpamTarget {
                chat_id: -100,
                user_id: MEMBER,
            },
            &Scope::Chat { chat_id: -100 },
            &facts(LiveAdminStatus::NotAdmin),
        );
        assert_eq!(
            decision,
            PolicyDecision::Deny {
                reason: DenyReason::NotReviewerOrChatAdmin,
                evidence_unavailable: false,
            }
        );
    }
}
