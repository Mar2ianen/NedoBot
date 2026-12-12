use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const DEFAULT_MUTE_DURATION: Duration = Duration::from_secs(24 * 60 * 60);
pub const WARNING_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub const WARNING_MUTE_DURATION: Duration = Duration::from_secs(5 * 24 * 60 * 60);
pub const WARNING_MUTE_THRESHOLD: i64 = 3;
pub const MAX_TARGETS_PER_BATCH: usize = 20;
pub const MAX_DURATION: Duration = Duration::from_secs(365 * 24 * 60 * 60);
pub const MIN_DURATION: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandKind {
    Mute,
    Ban,
    Warn,
    Unmute,
    Unban,
    Unwarn,
    Warns,
    Modlog,
    Undo,
}

impl CommandKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mute => "mute",
            Self::Ban => "ban",
            Self::Warn => "warn",
            Self::Unmute => "unmute",
            Self::Unban => "unban",
            Self::Unwarn => "unwarn",
            Self::Warns => "warns",
            Self::Modlog => "modlog",
            Self::Undo => "undo",
        }
    }

    pub fn mutates(self) -> bool {
        !matches!(self, Self::Warns | Self::Modlog)
    }

    pub fn requires_restrict_right(self) -> bool {
        matches!(
            self,
            Self::Mute | Self::Ban | Self::Warn | Self::Unmute | Self::Unban | Self::Undo
        )
    }
}

/// Typed sanction kind. Serializes to the exact strings stored in
/// `manual_moderation_actions.action` since the first migration; those
/// strings are the compatibility contract this enum pins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SanctionKind {
    Mute,
    Ban,
    Warn,
    AutoMute,
}

impl SanctionKind {
    pub const ALL: [Self; 4] = [Self::Mute, Self::Ban, Self::Warn, Self::AutoMute];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mute => "mute",
            Self::Ban => "ban",
            Self::Warn => "warn",
            Self::AutoMute => "auto_mute",
        }
    }

    pub fn from_db_str(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }

    /// Command kinds that map onto a sanction. `AutoMute` is an internal
    /// warn-escalation kind, never a command.
    pub fn from_command_kind(kind: CommandKind) -> Option<Self> {
        match kind {
            CommandKind::Mute => Some(Self::Mute),
            CommandKind::Ban => Some(Self::Ban),
            CommandKind::Warn => Some(Self::Warn),
            _ => None,
        }
    }
}

/// Lifecycle status of one sanction action row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionStatus {
    Pending,
    Processing,
    Applied,
    Failed,
    Unknown,
    Revoked,
    Superseded,
    Expired,
}

impl ActionStatus {
    pub const ALL: [Self; 8] = [
        Self::Pending,
        Self::Processing,
        Self::Applied,
        Self::Failed,
        Self::Unknown,
        Self::Revoked,
        Self::Superseded,
        Self::Expired,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Processing => "processing",
            Self::Applied => "applied",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
            Self::Revoked => "revoked",
            Self::Superseded => "superseded",
            Self::Expired => "expired",
        }
    }

    pub fn from_db_str(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}

/// Kind of one durable operation intent (external Telegram effect).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperationKind {
    Apply,
    Revoke,
    Undo,
    Restore,
    /// Historical rows from the operations migration; never written by
    /// current code, kept so `from_db_str` covers every stored value.
    Legacy,
}

impl OperationKind {
    pub const ALL: [Self; 5] = [
        Self::Apply,
        Self::Revoke,
        Self::Undo,
        Self::Restore,
        Self::Legacy,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Revoke => "revoke",
            Self::Undo => "undo",
            Self::Restore => "restore",
            Self::Legacy => "legacy",
        }
    }

    pub fn from_db_str(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

/// Lifecycle status of one operation intent row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperationStatus {
    Pending,
    Processing,
    Succeeded,
    Failed,
    Unknown,
}

impl OperationStatus {
    pub const ALL: [Self; 5] = [
        Self::Pending,
        Self::Processing,
        Self::Succeeded,
        Self::Failed,
        Self::Unknown,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Processing => "processing",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_db_str(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}

/// Lifecycle status of one moderation batch row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BatchStatus {
    Accepted,
    Prepared,
    Running,
    Completed,
    Unknown,
}

impl BatchStatus {
    pub const ALL: [Self; 5] = [
        Self::Accepted,
        Self::Prepared,
        Self::Running,
        Self::Completed,
        Self::Unknown,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Prepared => "prepared",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_db_str(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}

/// Append-only audit event kind (`manual_moderation_events.event`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuditEventKind {
    Requested,
    Applied,
    Failed,
    Unknown,
    Revoked,
    Superseded,
    UndoSkipped,
}

impl AuditEventKind {
    pub const ALL: [Self; 7] = [
        Self::Requested,
        Self::Applied,
        Self::Failed,
        Self::Unknown,
        Self::Revoked,
        Self::Superseded,
        Self::UndoSkipped,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Applied => "applied",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
            Self::Revoked => "revoked",
            Self::Superseded => "superseded",
            Self::UndoSkipped => "undo_skipped",
        }
    }

    pub fn from_db_str(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

pub fn should_escalate_warning(active_count: i64, has_active_restriction: bool) -> bool {
    active_count >= WARNING_MUTE_THRESHOLD && !has_active_restriction
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    pub kind: CommandKind,
    pub targets: Vec<String>,
    pub duration: Option<Duration>,
    pub reason: Option<String>,
    pub warn_id: Option<i64>,
    pub warn_all: bool,
    pub limit: i64,
}

/// How the numeric target was selected. Only `Username` carries a live
/// ownership obligation before any Telegram effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetResolutionSource {
    Username,
    UserId,
    Reply,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchTarget {
    pub user_id: i64,
    pub resolution_source: TargetResolutionSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_username: Option<String>,
}

impl BatchTarget {
    pub fn reply(user_id: i64) -> Self {
        Self {
            user_id,
            resolution_source: TargetResolutionSource::Reply,
            requested_username: None,
        }
    }

    pub fn numeric(user_id: i64) -> Self {
        Self {
            user_id,
            resolution_source: TargetResolutionSource::UserId,
            requested_username: None,
        }
    }

    pub fn username(user_id: i64, requested_username: String) -> Self {
        Self {
            user_id,
            resolution_source: TargetResolutionSource::Username,
            requested_username: Some(requested_username),
        }
    }

    /// Returns the normalized username only for targets whose command text was
    /// an `@username`; the recipient must re-confirm it against the live API.
    pub fn requested_username(&self) -> Option<&str> {
        (self.resolution_source == TargetResolutionSource::Username)
            .then_some(self.requested_username.as_deref())
            .flatten()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BatchRequestSnapshot {
    pub kind: CommandKind,
    /// Kept for compatibility with already persisted request JSON. New
    /// snapshots always fill both this list and `targets` consistently.
    pub target_user_ids: Vec<i64>,
    #[serde(default)]
    pub targets: Vec<BatchTarget>,
    pub duration_seconds: Option<u64>,
    pub reason: Option<String>,
    pub warn_id: Option<i64>,
    pub warn_all: bool,
    pub limit: i64,
}

impl BatchRequestSnapshot {
    pub fn from_parsed(parsed: &ParsedCommand, targets: Vec<BatchTarget>) -> Self {
        Self {
            kind: parsed.kind,
            target_user_ids: targets.iter().map(|target| target.user_id).collect(),
            targets,
            duration_seconds: parsed.duration.map(|duration| duration.as_secs()),
            reason: parsed.reason.clone(),
            warn_id: parsed.warn_id,
            warn_all: parsed.warn_all,
            limit: parsed.limit,
        }
    }

    /// Rebuilds the exact provenance captured at command creation. Legacy
    /// snapshots that only stored `target_user_ids` cannot prove that a target
    /// was not a username and therefore fail closed on resume.
    pub fn resume_targets(&self) -> Result<Vec<BatchTarget>, String> {
        if self.targets.is_empty() {
            if self.target_user_ids.is_empty() {
                return Ok(Vec::new());
            }
            return Err(
                "сохранённая команда не содержит сведений о том, как выбраны цели; повтори команду через reply или Telegram ID"
                    .to_string(),
            );
        }
        if self.targets.len() != self.target_user_ids.len()
            || self
                .targets
                .iter()
                .zip(&self.target_user_ids)
                .any(|(target, user_id)| target.user_id != *user_id)
        {
            return Err(
                "сохранённая команда содержит несогласованные цели; действие остановлено"
                    .to_string(),
            );
        }
        if self.targets.iter().any(|target| {
            target.resolution_source == TargetResolutionSource::Username
                && target.requested_username.is_none()
        }) {
            return Err(
                "сохранённая команда потеряла username цели; повтори команду через reply или Telegram ID"
                    .to_string(),
            );
        }
        Ok(self.targets.clone())
    }

    pub fn duration(&self) -> Option<Duration> {
        self.duration_seconds.map(Duration::from_secs)
    }

    pub fn parsed_command(&self) -> ParsedCommand {
        ParsedCommand {
            kind: self.kind,
            targets: Vec::new(),
            duration: self.duration(),
            reason: self.reason.clone(),
            warn_id: self.warn_id,
            warn_all: self.warn_all,
            limit: self.limit,
        }
    }
}

pub fn parse_command(kind: CommandKind, args: &str) -> Result<ParsedCommand, String> {
    let (head, reason) = split_reason(args)?;
    let tokens = head.split_whitespace().collect::<Vec<_>>();
    let mut parsed = ParsedCommand {
        kind,
        targets: Vec::new(),
        duration: None,
        reason,
        warn_id: None,
        warn_all: false,
        limit: 20,
    };

    if kind == CommandKind::Undo && !tokens.is_empty() {
        return Err("/undo не принимает аргументы".to_string());
    }
    if matches!(kind, CommandKind::Warns | CommandKind::Modlog) && parsed.reason.is_some() {
        return Err("для этой команды разделитель -- не используется".to_string());
    }

    match kind {
        CommandKind::Mute | CommandKind::Ban | CommandKind::Warn => {
            let mut remaining = tokens.as_slice();
            if let Some(first) = remaining.first().copied()
                && let Some(duration) = parse_duration_token(first)?
            {
                validate_finite_duration(duration)?;
                parsed.duration = Some(duration);
                remaining = &remaining[1..];
            }
            parsed.targets = parse_targets(remaining)?;
            if parsed.targets.len() > MAX_TARGETS_PER_BATCH {
                return Err(format!(
                    "за один раз можно указать не больше {MAX_TARGETS_PER_BATCH} пользователей"
                ));
            }
            if parsed.duration.is_none() {
                parsed.duration = match kind {
                    CommandKind::Mute => Some(DEFAULT_MUTE_DURATION),
                    CommandKind::Warn => Some(WARNING_TTL),
                    CommandKind::Ban => None,
                    _ => unreachable!(),
                };
            }
        }
        CommandKind::Unmute | CommandKind::Unban | CommandKind::Warns => {
            parsed.targets = parse_targets(&tokens)?;
            if parsed.targets.len() > MAX_TARGETS_PER_BATCH {
                return Err(format!(
                    "за один раз можно указать не больше {MAX_TARGETS_PER_BATCH} пользователей"
                ));
            }
        }
        CommandKind::Unwarn => {
            let mut target_tokens = Vec::new();
            for token in tokens {
                if token.eq_ignore_ascii_case("all") {
                    if parsed.warn_id.is_some() || parsed.warn_all {
                        return Err("укажи только один warn id или all".to_string());
                    }
                    parsed.warn_all = true;
                } else if let Some(id) = token.strip_prefix('#') {
                    let id = id.parse::<i64>().ok().filter(|id| *id > 0).ok_or_else(|| {
                        "warn id должен быть положительным числом после #".to_string()
                    })?;
                    if parsed.warn_id.replace(id).is_some() || parsed.warn_all {
                        return Err("укажи только один warn id или all".to_string());
                    }
                } else {
                    target_tokens.push(token);
                }
            }
            parsed.targets = parse_targets(&target_tokens)?;
            if parsed.targets.len() > MAX_TARGETS_PER_BATCH {
                return Err(format!(
                    "за один раз можно указать не больше {MAX_TARGETS_PER_BATCH} пользователей"
                ));
            }
        }
        CommandKind::Modlog => {
            let mut target_tokens = tokens.as_slice();
            if let Some(last) = tokens.last()
                && let Ok(limit) = last.parse::<i64>()
                && tokens.len() > 1
            {
                if !(1..=100).contains(&limit) {
                    return Err("лимит /modlog должен быть от 1 до 100".to_string());
                }
                parsed.limit = limit;
                target_tokens = &tokens[..tokens.len() - 1];
            }
            parsed.targets = parse_targets(target_tokens)?;
            if parsed.targets.len() > 1 {
                return Err("/modlog принимает не больше одной цели".to_string());
            }
        }
        CommandKind::Undo => {}
    }

    Ok(parsed)
}

fn split_reason(args: &str) -> Result<(&str, Option<String>), String> {
    let Some((head, reason)) = args.split_once("--") else {
        return Ok((args, None));
    };
    if reason.contains("--") {
        return Err("используй разделитель -- только один раз".to_string());
    }
    let reason = reason.trim();
    Ok((head, (!reason.is_empty()).then(|| reason.to_string())))
}

fn parse_targets(tokens: &[&str]) -> Result<Vec<String>, String> {
    tokens
        .iter()
        .map(|token| {
            let token = token.trim();
            if let Ok(user_id) = token.parse::<i64>() {
                if user_id > 0 {
                    return Ok(user_id.to_string());
                }
                return Err("Telegram ID должен быть положительным числом".to_string());
            }
            let Some(username) = token.strip_prefix('@') else {
                return Err(format!(
                    "непонятная цель {token:?}; используй @username или Telegram ID"
                ));
            };
            if username.is_empty()
                || username.len() > 32
                || !username
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            {
                return Err(format!("неверный username {token:?}"));
            }
            Ok(format!("@{}", username.to_ascii_lowercase()))
        })
        .collect()
}

fn parse_duration_token(token: &str) -> Result<Option<Duration>, String> {
    if !token.chars().next().is_some_and(|ch| ch.is_ascii_digit())
        || !token.chars().any(char::is_alphabetic)
    {
        return Ok(None);
    }
    let duration = parse_compound_duration(token)
        .ok_or_else(|| format!("неверный формат срока {token:?}; примеры: 30m, 2h, 3d, 2d3h"))?;
    Ok(Some(duration))
}

pub fn parse_compound_duration(value: &str) -> Option<Duration> {
    if value.is_empty() {
        return None;
    }
    let mut number = 0u64;
    let mut total = 0u64;
    let mut seen_unit = false;
    for ch in value.chars() {
        if ch.is_ascii_digit() {
            number = number
                .checked_mul(10)?
                .checked_add(ch.to_digit(10)? as u64)?;
            continue;
        }
        let multiplier = match ch {
            's' => 1,
            'm' => 60,
            'h' => 60 * 60,
            'd' => 24 * 60 * 60,
            _ => return None,
        };
        if number == 0 {
            return None;
        }
        total = total.checked_add(number.checked_mul(multiplier)?)?;
        number = 0;
        seen_unit = true;
    }
    if number != 0 || !seen_unit || total == 0 {
        return None;
    }
    Some(Duration::from_secs(total))
}

fn validate_finite_duration(duration: Duration) -> Result<(), String> {
    if duration < MIN_DURATION || duration > MAX_DURATION {
        return Err("срок должен быть от 60 секунд до 365 дней".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mute_and_ban_defaults_are_explicit() {
        assert_eq!(
            parse_command(CommandKind::Mute, "").unwrap().duration,
            Some(DEFAULT_MUTE_DURATION)
        );
        assert_eq!(parse_command(CommandKind::Ban, "").unwrap().duration, None);
    }

    #[test]
    fn warning_defaults_to_thirty_days_and_has_optional_reason() {
        let parsed = parse_command(CommandKind::Warn, "@someone").unwrap();
        assert_eq!(parsed.duration, Some(WARNING_TTL));
        assert_eq!(parsed.targets, ["@someone"]);
        assert_eq!(parsed.reason, None);

        let custom = parse_command(CommandKind::Warn, "7d @someone -- repeat").unwrap();
        assert_eq!(custom.duration, Some(Duration::from_secs(7 * 24 * 60 * 60)));
        assert_eq!(custom.reason.as_deref(), Some("repeat"));
    }

    #[test]
    fn parses_multiple_targets_and_optional_reason() {
        let parsed = parse_command(CommandKind::Mute, "2d3h @Alice 123456 -- repeat spam").unwrap();
        assert_eq!(parsed.duration, Some(Duration::from_secs(183600)));
        assert_eq!(parsed.targets, ["@alice", "123456"]);
        assert_eq!(parsed.reason.as_deref(), Some("repeat spam"));
    }

    #[test]
    fn rejects_malformed_and_out_of_bounds_durations() {
        for value in ["0h", "2x", "999999999999999999999d", "30s", "366d"] {
            assert!(parse_command(CommandKind::Mute, value).is_err(), "{value}");
        }
        assert_eq!(
            parse_command(CommandKind::Mute, "60s").unwrap().duration,
            Some(Duration::from_secs(60))
        );
    }

    #[test]
    fn duration_tokens_do_not_accept_duplicate_or_unordered_units() {
        assert_eq!(
            parse_compound_duration("2d3h"),
            Some(Duration::from_secs(183600))
        );
        assert_eq!(
            parse_compound_duration("3h2d"),
            Some(Duration::from_secs(183600))
        );
        assert_eq!(parse_compound_duration("2dd"), None);
        assert_eq!(parse_compound_duration("2d3"), None);
    }

    #[test]
    fn batch_target_count_is_bounded() {
        let users = (1..=21)
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(parse_command(CommandKind::Warn, &users).is_err());
    }

    #[test]
    fn unwind_warn_parser_accepts_specific_or_all() {
        let by_id = parse_command(CommandKind::Unwarn, "@alice #8").unwrap();
        assert_eq!(by_id.warn_id, Some(8));
        let all = parse_command(CommandKind::Unwarn, "@alice all").unwrap();
        assert!(all.warn_all);
    }

    /// Boundary pins from Gamma survivors (relational gt_to_ge/ge_to_gt
    /// mutants survived the property suite at the exact-limit inputs).
    #[test]
    fn exact_limit_inputs_are_accepted_and_just_over_limit_rejected() {
        // Batch limit: exactly MAX_TARGETS_PER_BATCH is accepted (> vs >=).
        let twenty = (1..=MAX_TARGETS_PER_BATCH)
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            parse_command(CommandKind::Unban, &twenty)
                .unwrap()
                .targets
                .len(),
            MAX_TARGETS_PER_BATCH
        );
        let twenty_one = format!("{twenty} 999999");
        assert!(parse_command(CommandKind::Unban, &twenty_one).is_err());
        // Same boundary in the Mute/Warn and Unwarn branches (separate
        // checks in parse_command, each mutated independently).
        assert_eq!(
            parse_command(CommandKind::Mute, &format!("2h {twenty}"))
                .unwrap()
                .targets
                .len(),
            MAX_TARGETS_PER_BATCH
        );
        assert!(parse_command(CommandKind::Mute, &format!("2h {twenty_one}")).is_err());
        assert_eq!(
            parse_command(CommandKind::Unwarn, &format!("{twenty} #8"))
                .unwrap()
                .targets
                .len(),
            MAX_TARGETS_PER_BATCH
        );
        assert!(parse_command(CommandKind::Unwarn, &format!("{twenty_one} #8")).is_err());

        // Duration upper bound is inclusive: exactly 365d passes.
        let parsed = parse_command(CommandKind::Mute, "365d").unwrap();
        assert_eq!(parsed.duration, Some(MAX_DURATION));

        // warn id must be > 0: #0 rejects (id >= 0 mutant guard).
        assert!(parse_command(CommandKind::Unwarn, "@alice #0").is_err());
        assert!(parse_command(CommandKind::Unwarn, "@alice #-3").is_err());

        // Modlog: a single numeric token is a target, not a limit
        // (tokens.len() > 1 guard); two targets reject (> 1 guard).
        let single = parse_command(CommandKind::Modlog, "5").unwrap();
        assert_eq!(single.targets, ["5"]);
        assert_eq!(single.limit, 20);
        assert!(parse_command(CommandKind::Modlog, "@alice @bob").is_err());
        let with_limit = parse_command(CommandKind::Modlog, "@alice 100").unwrap();
        assert_eq!(with_limit.limit, 100);
        assert!(parse_command(CommandKind::Modlog, "@alice 101").is_err());
    }

    /// Pins for BatchRequestSnapshot::resume_targets relational mutants
    /// found surviving by Gamma (eq_to_ne on source, ne_to_eq on lists).
    #[test]
    fn resume_targets_rejects_inconsistent_snapshots() {
        let mut ok = BatchRequestSnapshot {
            kind: CommandKind::Ban,
            target_user_ids: vec![42],
            targets: vec![BatchTarget::numeric(42)],
            duration_seconds: None,
            reason: None,
            warn_id: None,
            warn_all: false,
            limit: 20,
        };
        assert_eq!(ok.resume_targets().unwrap().len(), 1);

        ok.target_user_ids = vec![42, 43];
        assert!(ok.resume_targets().is_err(), "length mismatch must reject");

        ok.target_user_ids = vec![43];
        assert!(ok.resume_targets().is_err(), "id mismatch must reject");

        // Username source without a recorded username fails closed.
        ok.target_user_ids = vec![42];
        ok.targets = vec![BatchTarget {
            user_id: 42,
            resolution_source: TargetResolutionSource::Username,
            requested_username: None,
        }];
        assert!(ok.resume_targets().is_err());
    }

    #[test]
    fn requested_username_only_for_username_sourced_targets() {
        let by_name = BatchTarget::username(7, "@Alice".to_owned());
        assert_eq!(by_name.requested_username(), Some("@Alice"));
        // A recorded username on a non-username source must not leak out.
        let numeric = BatchTarget {
            user_id: 7,
            resolution_source: TargetResolutionSource::UserId,
            requested_username: Some("@Alice".to_owned()),
        };
        assert_eq!(numeric.requested_username(), None);
    }

    /// Characterization pins: enum serialization must stay byte-identical
    /// to the strings the existing schema and queries use.
    #[test]
    fn sanction_kind_serialization_is_pinned_to_stored_strings() {
        let pinned = [
            (SanctionKind::Mute, "mute"),
            (SanctionKind::Ban, "ban"),
            (SanctionKind::Warn, "warn"),
            (SanctionKind::AutoMute, "auto_mute"),
        ];
        assert_eq!(SanctionKind::ALL.len(), pinned.len());
        for (kind, stored) in pinned {
            assert_eq!(kind.as_str(), stored);
            assert_eq!(SanctionKind::from_db_str(stored), Some(kind));
        }
        for unknown in ["", "MUTE", "Mute", "kick", "mute ", " unmute"] {
            assert_eq!(SanctionKind::from_db_str(unknown), None, "{unknown:?}");
        }
        assert_eq!(
            SanctionKind::from_command_kind(CommandKind::Mute),
            Some(SanctionKind::Mute)
        );
        assert_eq!(
            SanctionKind::from_command_kind(CommandKind::Ban),
            Some(SanctionKind::Ban)
        );
        assert_eq!(
            SanctionKind::from_command_kind(CommandKind::Warn),
            Some(SanctionKind::Warn)
        );
        assert_eq!(SanctionKind::from_command_kind(CommandKind::Undo), None);
        assert_eq!(SanctionKind::from_command_kind(CommandKind::Unwarn), None);
    }

    #[test]
    fn status_enums_serialization_is_pinned_to_stored_strings() {
        let actions = [
            (ActionStatus::Pending, "pending"),
            (ActionStatus::Processing, "processing"),
            (ActionStatus::Applied, "applied"),
            (ActionStatus::Failed, "failed"),
            (ActionStatus::Unknown, "unknown"),
            (ActionStatus::Revoked, "revoked"),
            (ActionStatus::Superseded, "superseded"),
            (ActionStatus::Expired, "expired"),
        ];
        assert_eq!(ActionStatus::ALL.len(), actions.len());
        for (status, stored) in actions {
            assert_eq!(status.as_str(), stored);
            assert_eq!(ActionStatus::from_db_str(stored), Some(status));
        }

        let operations = [
            (OperationKind::Apply, "apply"),
            (OperationKind::Revoke, "revoke"),
            (OperationKind::Undo, "undo"),
            (OperationKind::Restore, "restore"),
            (OperationKind::Legacy, "legacy"),
        ];
        assert_eq!(OperationKind::ALL.len(), operations.len());
        for (kind, stored) in operations {
            assert_eq!(kind.as_str(), stored);
            assert_eq!(OperationKind::from_db_str(stored), Some(kind));
        }

        let operation_statuses = [
            (OperationStatus::Pending, "pending"),
            (OperationStatus::Processing, "processing"),
            (OperationStatus::Succeeded, "succeeded"),
            (OperationStatus::Failed, "failed"),
            (OperationStatus::Unknown, "unknown"),
        ];
        assert_eq!(OperationStatus::ALL.len(), operation_statuses.len());
        for (status, stored) in operation_statuses {
            assert_eq!(status.as_str(), stored);
            assert_eq!(OperationStatus::from_db_str(stored), Some(status));
        }

        let batches = [
            (BatchStatus::Accepted, "accepted"),
            (BatchStatus::Prepared, "prepared"),
            (BatchStatus::Running, "running"),
            (BatchStatus::Completed, "completed"),
            (BatchStatus::Unknown, "unknown"),
        ];
        assert_eq!(BatchStatus::ALL.len(), batches.len());
        for (status, stored) in batches {
            assert_eq!(status.as_str(), stored);
            assert_eq!(BatchStatus::from_db_str(stored), Some(status));
        }

        let events = [
            (AuditEventKind::Requested, "requested"),
            (AuditEventKind::Applied, "applied"),
            (AuditEventKind::Failed, "failed"),
            (AuditEventKind::Unknown, "unknown"),
            (AuditEventKind::Revoked, "revoked"),
            (AuditEventKind::Superseded, "superseded"),
            (AuditEventKind::UndoSkipped, "undo_skipped"),
        ];
        assert_eq!(AuditEventKind::ALL.len(), events.len());
        for (kind, stored) in events {
            assert_eq!(kind.as_str(), stored);
            assert_eq!(AuditEventKind::from_db_str(stored), Some(kind));
        }

        for unknown in ["", "APPLIED", "done", "pending "] {
            assert_eq!(ActionStatus::from_db_str(unknown), None, "{unknown:?}");
            assert_eq!(OperationStatus::from_db_str(unknown), None, "{unknown:?}");
            assert_eq!(BatchStatus::from_db_str(unknown), None, "{unknown:?}");
            assert_eq!(AuditEventKind::from_db_str(unknown), None, "{unknown:?}");
            assert_eq!(OperationKind::from_db_str(unknown), None, "{unknown:?}");
        }
    }

    #[test]
    fn third_active_warning_escalates_once_until_restriction_is_cleared() {
        assert!(!should_escalate_warning(2, false));
        assert!(should_escalate_warning(3, false));
        assert!(!should_escalate_warning(4, true));
    }

    fn property_seed() -> u64 {
        std::env::var("NEDOBOT_PROPTEST_SEED")
            .map(|value| {
                value
                    .parse::<u64>()
                    .expect("NEDOBOT_PROPTEST_SEED must be an unsigned integer")
            })
            .unwrap_or(0x01_02_03_04_05_06_07_08)
    }

    fn fixed_runner() -> proptest::test_runner::TestRunner {
        proptest::test_runner::TestRunner::new(proptest::test_runner::Config {
            cases: 256,
            rng_seed: proptest::test_runner::RngSeed::Fixed(property_seed()),
            failure_persistence: None,
            ..proptest::test_runner::Config::default()
        })
    }

    /// Characterization pin: `+42` parses as numeric id 42 today
    /// (i64::from_str semantics). Tightening is a separate fix decision.
    #[test]
    fn plus_prefixed_numeric_target_is_accepted_as_id() {
        let parsed = parse_command(CommandKind::Unban, "+42").unwrap();
        assert_eq!(parsed.targets, ["42"]);
    }

    #[test]
    fn generated_compound_duration_matches_independent_sum_oracle() {
        use proptest::prelude::*;

        // (amount, unit-index) — oracle multiplies independently of production.
        let strategy = proptest::collection::vec((1_u64..10_000, 0_usize..4), 1..=4);
        let mut runner = fixed_runner();
        runner
            .run(&strategy, |components| {
                let units = ['s', 'm', 'h', 'd'];
                let multipliers = [1_u64, 60, 3_600, 86_400];
                let (mut text, mut expected) = (String::new(), 0_u64);
                for (amount, unit) in &components {
                    text.push_str(&amount.to_string());
                    text.push(units[*unit]);
                    expected += amount * multipliers[*unit];
                }
                prop_assert_eq!(
                    parse_compound_duration(&text),
                    Some(Duration::from_secs(expected))
                );
                Ok(())
            })
            .expect("generated compound duration property");
    }

    #[test]
    fn generated_zero_or_overflowing_duration_components_reject_without_panic() {
        use proptest::prelude::*;

        // Any duration whose first component amount is 0 must reject,
        // whatever follows (checked at the first unit).
        let zero_first = (
            prop_oneof![Just("s"), Just("m"), Just("h"), Just("d")],
            "[0-9smhd]{0,12}",
        )
            .prop_map(|(unit, rest)| format!("0{unit}{rest}"));
        // Huge digit runs overflow the checked accumulator -> None.
        let huge = (
            "[0-9]{19,25}",
            prop_oneof![Just("s"), Just("m"), Just("h"), Just("d")],
        )
            .prop_map(|(digits, unit)| format!("{digits}{unit}"));
        // Valid shape, then garbage tail must reject rather than truncate.
        let valid_then_garbage = (
            "[1-9][0-9]{0,3}",
            prop_oneof![Just("s"), Just("m"), Just("h"), Just("d")],
            ".*",
        )
            .prop_map(|(amount, unit, rest)| format!("{amount}{unit}{rest}"));
        let strategy = prop_oneof![zero_first, huge, valid_then_garbage];
        let mut runner = fixed_runner();
        let rejected = std::cell::Cell::new(0_usize);
        runner
            .run(&strategy, |text| {
                match parse_compound_duration(&text) {
                    Some(duration) => prop_assert!(duration > Duration::ZERO),
                    None => rejected.set(rejected.get() + 1),
                }
                Ok(())
            })
            .expect("generated duration rejection property");
        assert!(
            rejected.get() > 100,
            "rejection branches hit only {}/256",
            rejected.get()
        );
        // Sum-overflow pins: checked_add on the total must not wrap.
        for value in [
            "0s",
            "0d1h",
            "999999999999999999999d",
            "18446744073709551615d",
            "18446744073709551615s1s",
            "9223372036854775807d9223372036854775807d",
        ] {
            assert_eq!(parse_compound_duration(value), None, "{value}");
        }
    }

    #[test]
    fn leading_zero_numeric_target_canonicalizes() {
        // Mutation guard: preserving the raw token "0042" must fail here.
        let parsed = parse_command(CommandKind::Unban, "0042").unwrap();
        assert_eq!(parsed.targets, ["42"]);
    }

    #[test]
    fn generated_targets_normalize_to_oracle() {
        use proptest::prelude::*;

        // Valid targets only: canonical numeric ids and @usernames.
        let numeric = (1_i64..=i64::MAX).prop_map(|id| id.to_string());
        let username = ("[A-Za-z0-9_]{1,32}").prop_map(|name| format!("@{name}"));
        let strategy = proptest::collection::vec(
            proptest::prop_oneof![numeric, username],
            0..=MAX_TARGETS_PER_BATCH,
        );
        let mut runner = fixed_runner();
        runner
            .run(&strategy, |tokens| {
                // Independent oracle: numeric -> canonical decimal,
                // username -> lowercased @name.
                let expected: Vec<String> = tokens
                    .iter()
                    .map(|token| match token.parse::<i64>() {
                        Ok(id) => id.to_string(),
                        Err(_) => token.to_ascii_lowercase(),
                    })
                    .collect();
                let joined = tokens.join(" ");
                let parsed = parse_command(CommandKind::Unban, &joined)
                    .expect("generated valid targets must parse");
                prop_assert_eq!(parsed.targets, expected);
                Ok(())
            })
            .expect("generated targets property");
    }

    #[test]
    fn generated_command_soups_keep_structural_invariants() {
        use proptest::prelude::*;

        let pool = prop_oneof![
            Just("2h"),
            Just("60s"),
            Just("0s"),
            Just("@Alice"),
            Just("@bad!"),
            Just("42"),
            Just("-1"),
            Just("0"),
            Just("+42"),
            Just("all"),
            Just("#8"),
            Just("#0"),
            Just("--"),
            Just("reason"),
        ];
        let strategy = (
            (0_usize..9).prop_map(|index| match index {
                0 => CommandKind::Mute,
                1 => CommandKind::Ban,
                2 => CommandKind::Warn,
                3 => CommandKind::Unmute,
                4 => CommandKind::Unban,
                5 => CommandKind::Unwarn,
                6 => CommandKind::Warns,
                7 => CommandKind::Modlog,
                _ => CommandKind::Undo,
            }),
            proptest::collection::vec(pool, 0..=8),
        );
        let mut runner = fixed_runner();
        runner
            .run(&strategy, |(kind, tokens)| {
                let joined = tokens.join(" ");
                if let Ok(parsed) = parse_command(kind, &joined) {
                    prop_assert!(parsed.targets.len() <= MAX_TARGETS_PER_BATCH);
                    if kind == CommandKind::Modlog {
                        prop_assert!(parsed.targets.len() <= 1);
                        prop_assert!((1..=100).contains(&parsed.limit));
                    }
                    if kind == CommandKind::Undo {
                        prop_assert!(parsed.targets.is_empty());
                    }
                    if parsed.warn_all {
                        prop_assert!(parsed.warn_id.is_none());
                    }
                    for target in &parsed.targets {
                        let valid = target.strip_prefix('@').is_some_and(|name| {
                            !name.is_empty()
                                && name.len() <= 32
                                && name
                                    .chars()
                                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                                && name.chars().all(|ch| !ch.is_ascii_uppercase())
                        }) || target
                            .parse::<i64>()
                            .is_ok_and(|id| id > 0 && id.to_string() == *target);
                        prop_assert!(valid, "unnormalized target {target:?}");
                    }
                }
                Ok(())
            })
            .expect("generated command soup property");
    }

    #[test]
    fn undo_rejects_any_argument_token() {
        // Mutation guard for the Undo guard: dropping it must fail here.
        assert!(parse_command(CommandKind::Undo, "42").is_err());
        assert!(parse_command(CommandKind::Undo, "@alice").is_err());
        assert!(parse_command(CommandKind::Undo, "").is_ok());
    }

    #[test]
    fn reason_split_is_metamorphic_on_surrounding_whitespace() {
        let base = parse_command(CommandKind::Mute, "@alice 42 -- спам").unwrap();
        let padded = parse_command(CommandKind::Mute, "  @alice   42   --   спам  ").unwrap();
        assert_eq!(base.targets, padded.targets);
        assert_eq!(base.reason, padded.reason);
        assert!(parse_command(CommandKind::Mute, "@alice -- one -- two").is_err());
        assert_eq!(
            parse_command(CommandKind::Mute, "@alice --")
                .unwrap()
                .reason,
            None
        );
    }
}
