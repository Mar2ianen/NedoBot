use chrono::{DateTime, Utc};

use crate::telegram::html::Html;

/// Тип агрегированных данных приложения, не зависящий от дополнительных
/// модулей общей статистики и изменений их состава.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UserActivity {
    pub messages: i64,
    pub replies: i64,
    pub links: i64,
    pub media: i64,
    pub voices: i64,
    pub reactions_received: i64,
}

#[derive(Clone, Copy)]
pub enum StatsPeriod {
    Day,
    Week,
    Month,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatsRender {
    Html,
    Rich,
}

/// Fixed bounds shared by every query of one period report.
///
/// The repository computes the editorial 05:00 Moscow start; callers bind both
/// timestamps rather than independently evaluating `now()` in each query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReportWindow {
    pub start_at: DateTime<Utc>,
    pub end_at: DateTime<Utc>,
    pub chat_day_index: i64,
}

impl ReportWindow {
    pub const fn new(start_at: DateTime<Utc>, end_at: DateTime<Utc>, chat_day_index: i64) -> Self {
        Self {
            start_at,
            end_at,
            chat_day_index,
        }
    }
}

#[derive(Clone)]
pub struct ChatStatsSummary {
    pub start_at: DateTime<Utc>,
    /// User-authored discussion messages in the report window.
    pub messages: i64,
    /// Distinct human authors of messages in the report window.
    pub active_users: i64,
    /// Human messages that reply to another message.
    pub replies: i64,
    /// Human messages containing one or more links.
    pub links: i64,
    /// Human messages with any supported media type; a message counts once.
    pub media: i64,
    pub channel_posts: i64,
    pub bot_comments: i64,
    /// Human messages in the report window replying directly to any sent bot comment.
    pub replies_to_bot: i64,
    /// Added reaction identities in event updates; removals do not decrement this.
    pub reaction_additions: i64,
    /// Messages whose latest stored reaction-count snapshot was updated in the window.
    pub messages_with_reaction_count_update: i64,
    /// Sum of latest stored reaction counts on bot comments created in the window.
    pub bot_comment_reactions: i64,
    /// Present-state transitions, including `restricted.is_member` changes.
    pub joins: i64,
    pub leaves: i64,
}

/// Complete period data shared by the Telegram HTML and Rich renderers.
/// Renderer modules only format this model; SQL lives in `stats::repo`.
#[derive(Clone)]
pub struct ChatStatsReportData {
    pub period: StatsPeriod,
    pub summary: ChatStatsSummary,
    pub attraction: AttractionMetrics,
    pub top_users: Vec<PeriodTopUser>,
    pub bot_comments: Vec<BotCommentStats>,
    pub reaction_sentiment: teloxide_statistics::sentiment::SentimentCounts,
    pub daily_active: Vec<DailyActive>,
    pub daily_activity_summary: Option<DailyActivitySummary>,
    pub retention: RetentionSummary,
    /// Live member count at report time for the engagement denominator.
    /// `None` when the Bot API lookup fails; renderers show a dash.
    pub member_count: Option<i64>,
}

/// Business metrics derived once on the data model. Renderers only
/// format these values; the formulas live here (and only here) so HTML
/// and Rich can never disagree on the numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChatDerivedMetrics {
    /// Messages per active user; `None` when there are no active users.
    pub per_active: Option<f64>,
    pub reply_share: Option<f64>,
    /// Active users over live member count; `None` without a positive count.
    pub engagement_rate: Option<f64>,
    pub sentiment_positivity: Option<f64>,
}

impl ChatStatsReportData {
    pub fn derived_metrics(&self) -> ChatDerivedMetrics {
        let summary = &self.summary;
        ChatDerivedMetrics {
            per_active: (summary.active_users != 0)
                .then(|| summary.messages as f64 / summary.active_users as f64),
            reply_share: teloxide_statistics::engagement::reply_share(
                summary.replies.max(0) as u64,
                summary.messages.max(0) as u64,
            ),
            engagement_rate: self
                .member_count
                .filter(|&total| total > 0)
                .and_then(|total| {
                    teloxide_statistics::engagement::engagement_rate(
                        summary.active_users.max(0) as u64,
                        total as u64,
                    )
                }),
            sentiment_positivity: self.reaction_sentiment.positivity(),
        }
    }
}

#[derive(Clone)]
pub struct DailyActive {
    /// Moscow reporting date with the 05:00 boundary; zero-activity days are present.
    pub day: chrono::NaiveDate,
    pub users: i64,
}

#[derive(Clone, Copy)]
pub struct DailyActivitySummary {
    /// Mean active users across every reporting day, including zero-activity days.
    pub average_users: f64,
    pub max_users: i64,
}

impl DailyActivitySummary {
    pub fn from_days(days: &[DailyActive]) -> Option<Self> {
        if days.is_empty() {
            return None;
        }
        let total = days.iter().map(|day| i128::from(day.users)).sum::<i128>();
        let max_users = days.iter().map(|day| day.users).max().unwrap_or(0);
        Some(Self {
            average_users: total as f64 / days.len() as f64,
            max_users,
        })
    }
}

/// Cohort return rates: share of each first-day cohort active again after
/// the offset, averaged over complete cohorts. `None` without cohorts.
#[derive(Clone, Default)]
pub struct RetentionSummary {
    pub d1: Option<f64>,
    pub d7: Option<f64>,
    pub d30: Option<f64>,
}

#[derive(Clone)]
pub struct AttractionMetrics {
    /// Averages across fully completed post-comment windows only.
    pub messages_5m: String,
    pub messages_30m: String,
    pub messages_24h: String,
    pub users_30m: String,
}

#[derive(Clone)]
pub struct PeriodTopUser {
    pub user: UserPresentation,
    pub username: Option<String>,
    pub messages: i64,
    pub replies: i64,
    pub links: i64,
    /// Number of messages with supported media; voice messages are included.
    pub media: i64,
}

#[derive(Clone)]
pub struct BotCommentStats {
    pub source_message_id: i32,
    pub response: String,
    /// `None` until the complete 30-minute window fits inside the report window.
    pub messages_30m: Option<i64>,
    /// Direct human non-command replies in the same complete 30-minute window.
    pub direct_replies: Option<i64>,
    /// Latest stored count on this bot comment; zero when no snapshot row exists.
    pub reactions: i64,
}

#[derive(Clone)]
pub struct TopMessagesReportData {
    pub users: Vec<TopMessageUser>,
}

#[derive(Clone)]
pub struct TopWordReportData {
    pub word: String,
    pub users: Vec<TopWordUser>,
}

#[derive(Clone)]
pub struct TopWordUser {
    pub user: UserPresentation,
    pub username: Option<String>,
    pub occurrences: i64,
}

#[derive(Clone)]
pub struct TopMessageUser {
    pub user: UserPresentation,
    pub username: Option<String>,
    pub activity: UserActivity,
}

#[derive(Clone)]
pub struct TopReactedReportData {
    pub messages: Vec<TopReactedMessage>,
}

#[derive(Clone)]
pub struct TopReactedMessage {
    pub message_id: i32,
    pub user: UserPresentation,
    pub username: Option<String>,
    pub text: Option<String>,
    pub media: MessageMediaPreview,
    pub total_count: i64,
}

#[derive(Clone, Copy, Default)]
pub struct MessageMediaPreview {
    pub has_photo: bool,
    pub has_video: bool,
    pub has_document: bool,
    pub has_audio: bool,
    pub has_voice: bool,
    pub has_sticker: bool,
    pub has_animation: bool,
}

#[derive(Clone)]
pub struct UserStatsReportData {
    pub user: UserPresentation,
    pub membership_context: crate::db::membership::MembershipContext,
    pub username: Option<String>,
    pub bio: Option<String>,
    pub observed_at: Option<String>,
    pub moderation: UserModerationSummary,
    pub written_tag: Option<String>,
    pub first_seen_at: String,
    pub last_seen_at: String,
    pub first_message_id: String,
    pub last_message_id: String,
    pub first_seen_days_ago: Option<i64>,
    pub last_seen_days_ago: Option<i64>,
    pub activity: UserActivity,
    pub activity_extras: UserActivityExtras,
    pub top_words: Vec<(String, i64)>,
}

#[derive(Clone, Default)]
pub struct UserModerationSummary {
    pub active_restriction: Option<String>,
    pub restriction_expires_at: Option<DateTime<Utc>>,
    pub active_warnings: i64,
    pub unknown_restriction: bool,
}

#[derive(Clone)]
pub struct UserActivityExtras {
    pub active_days: i64,
    /// Reaction-addition events observed for this user, not current reactions.
    pub reactions_given: i64,
    /// Human messages anywhere below a channel post in its reply tree.
    pub post_comments: i64,
    /// Human messages replying directly to a sent bot comment.
    pub replies_to_bot: i64,
}

#[derive(Clone)]
pub struct UserPresentation {
    pub user_id: i64,
    pub display_name: String,
    pub is_bot: bool,
    pub status: Option<String>,
    pub is_admin: bool,
    pub is_present: Option<bool>,
}

/// Канонический URL профиля пользователя: валидный Telegram username —
/// https://t.me/<name>, иначе глубокая ссылка tg://user?id= (D5).
pub fn valid_telegram_username(username: &str) -> Option<&str> {
    let normalized = username.trim().trim_start_matches('@');
    let valid = (5..=32).contains(&normalized.len())
        && normalized
            .bytes()
            .all(|character| character.is_ascii_alphanumeric() || character == b'_');
    valid.then_some(normalized)
}

pub fn profile_url_for(user_id: i64, username: Option<&str>) -> String {
    username.and_then(valid_telegram_username).map_or_else(
        || format!("tg://user?id={user_id}"),
        |name| format!("https://t.me/{name}"),
    )
}

impl UserPresentation {
    // Keep Telegram HTML user formatting in one place so stats reports do not
    // expose raw IDs or drift into several slightly different formats.
    pub fn linked_name(&self) -> String {
        self.linked_name_with_username(None)
    }

    /// D5: один канонический выбор ссылки на профиль для Rich и HTML —
    /// валидный username даёт t.me, иначе tg://user?id=.
    pub fn linked_name_with_username(&self, username: Option<&str>) -> String {
        let visible = if self.display_name.trim().is_empty() {
            "пользователь"
        } else {
            self.display_name.trim()
        };

        Html::link(visible, profile_url_for(self.user_id, username)).into_string()
    }

    pub fn badges(&self) -> String {
        let mut parts = Vec::new();

        if self.is_bot {
            parts.push("бот");
        }

        if self.is_admin {
            parts.push("админ");
        } else if let Some(status) = self.status.as_deref() {
            parts.push(human_member_status(status));
        } else if self.is_present == Some(true) {
            parts.push("в чате");
        } else if self.is_present == Some(false) {
            parts.push("не в чате");
        }

        if parts.is_empty() {
            "статус неизвестен".to_string()
        } else {
            parts.join(", ")
        }
    }

    pub fn linked_with_badges(&self, username: Option<&str>) -> String {
        format!(
            "{} ({})",
            self.linked_name_with_username(username),
            self.badges()
        )
    }

    pub fn linked_with_known_badges(&self, username: Option<&str>) -> String {
        let badges = self.badges();
        if badges == "статус неизвестен" {
            self.linked_name_with_username(username)
        } else {
            format!("{} ({badges})", self.linked_name_with_username(username))
        }
    }
}

pub fn display_name(
    username: Option<&str>,
    first_name: Option<&str>,
    last_name: Option<&str>,
    fallback_user_id: i64,
) -> String {
    let full_name = format!(
        "{} {}",
        first_name.unwrap_or_default(),
        last_name.unwrap_or_default()
    )
    .trim()
    .to_string();

    if !full_name.is_empty() {
        return full_name;
    }

    if let Some(username) = username.filter(|value| !value.trim().is_empty()) {
        username.trim_start_matches('@').to_string()
    } else {
        fallback_user_id.to_string()
    }
}

fn human_member_status(status: &str) -> &'static str {
    match status {
        "administrator" => "админ",
        "owner" => "владелец",
        "member" => "в чате",
        "restricted" => "ограничен",
        "left" => "не в чате",
        "banned" => "забанен",
        _ => "статус неизвестен",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_prefers_real_name_over_username() {
        assert_eq!(
            display_name(Some("Chechulinm"), Some("Михаил"), Some("Чечулин"), 42),
            "Михаил Чечулин"
        );
    }

    fn report_data(
        messages: i64,
        active_users: i64,
        replies: i64,
        member_count: Option<i64>,
    ) -> ChatStatsReportData {
        ChatStatsReportData {
            period: StatsPeriod::Day,
            summary: ChatStatsSummary {
                start_at: chrono::DateTime::from_timestamp(0, 0).unwrap(),
                messages,
                active_users,
                replies,
                links: 0,
                media: 0,
                channel_posts: 0,
                bot_comments: 0,
                replies_to_bot: 0,
                reaction_additions: 0,
                messages_with_reaction_count_update: 0,
                bot_comment_reactions: 0,
                joins: 0,
                leaves: 0,
            },
            attraction: AttractionMetrics {
                messages_5m: String::new(),
                messages_30m: String::new(),
                messages_24h: String::new(),
                users_30m: String::new(),
            },
            top_users: Vec::new(),
            bot_comments: Vec::new(),
            reaction_sentiment: teloxide_statistics::sentiment::SentimentCounts {
                positive: 3,
                negative: 1,
                undefined: 0,
                unknown: 0,
            },
            daily_active: Vec::new(),
            daily_activity_summary: None,
            retention: RetentionSummary {
                d1: None,
                d7: None,
                d30: None,
            },
            member_count,
        }
    }

    #[test]
    fn derived_metrics_match_the_legacy_renderer_formulas() {
        let derived = report_data(100, 40, 25, Some(200)).derived_metrics();
        assert_eq!(derived.per_active, Some(2.5));
        assert_eq!(derived.reply_share, Some(0.25));
        assert_eq!(derived.engagement_rate, Some(0.2));
        assert_eq!(derived.sentiment_positivity, Some(0.75));

        // Zero active users: per-active is unavailable, not a division.
        let derived = report_data(100, 0, 25, Some(200)).derived_metrics();
        assert_eq!(derived.per_active, None);
        assert_eq!(derived.engagement_rate, Some(0.0));

        // Missing/zero member count: engagement unavailable (dash), not 0%.
        assert_eq!(
            report_data(100, 40, 25, None)
                .derived_metrics()
                .engagement_rate,
            None
        );
        assert_eq!(
            report_data(100, 40, 25, Some(0))
                .derived_metrics()
                .engagement_rate,
            None
        );

        // Negative counters clamp to zero before the engagement crate call.
        let derived = report_data(-5, 40, -1, Some(200)).derived_metrics();
        assert_eq!(derived.per_active, Some(-0.125));
        assert_eq!(derived.reply_share, None);
    }

    #[test]
    fn display_name_uses_username_without_at_as_fallback() {
        assert_eq!(
            display_name(Some("@Chechulinm"), None, None, 42),
            "Chechulinm"
        );
    }
}
