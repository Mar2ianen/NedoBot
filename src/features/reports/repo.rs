use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgPool, Row};
use teloxide::utils::time::{DateTimeFormat, DateTimeToken, TimeContext};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportResolution {
    Pending,
    Accepted,
    Rejected,
}

impl ReportResolution {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReportCard {
    pub id: i64,
    pub chat_id: i64,
    pub message_id: i32,
    pub reporter_user_id: i64,
    pub reported_user_id: i64,
    pub reason: String,
    pub target_text: Option<String>,
    pub target_media: String,
    pub target_reply_to_message_id: Option<i32>,
    pub target_created_at: DateTime<Utc>,
    pub reporter_snapshot: Value,
    pub target_snapshot: Value,
    pub resolution: ReportResolution,
    pub profile_username: Option<String>,
    // Kept in the report projection for a future media-mode card. The current
    // typed-block card cannot safely embed InputMediaPhoto with this teloxide
    // fork because Telegram rejects its nested payload without `type`.
    #[allow(dead_code)]
    pub profile_photo_file_id: Option<String>,
    pub profile_first_name: Option<String>,
    pub profile_last_name: Option<String>,
    pub profile_is_bot: Option<bool>,
    pub profile_is_premium: Option<bool>,
    pub profile_language_code: Option<String>,
    pub profile_bio: Option<String>,
    pub personal_channel_title: Option<String>,
    pub personal_channel_username: Option<String>,
    pub personal_channel_has_adult_links: Option<bool>,
    pub first_seen_at: Option<DateTime<Utc>>,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub message_count: Option<i64>,
    pub reply_count: Option<i64>,
    pub link_count: Option<i64>,
    pub media_count: Option<i64>,
    pub is_spammer: Option<bool>,
    pub spam_score: Option<i32>,
    pub spam_type: Option<String>,
    pub spam_reason: Option<String>,
    pub spam_types: Option<Value>,
    pub spam_profile_labels: Option<Value>,
    pub member_status: Option<String>,
    pub is_admin: Option<bool>,
    pub is_present: Option<bool>,
    pub member_observed_at: Option<DateTime<Utc>>,
    pub audit_analyzed_at: Option<DateTime<Utc>>,
    pub audit_risk_score: Option<i32>,
    pub audit_risk_level: Option<String>,
    pub audit_primary_risk_class: Option<String>,
    pub audit_risk_labels: Option<Value>,
    pub audit_risk_reasons: Option<Value>,
    pub profile_summary: String,
    pub activity_summary: String,
    pub spam_summary: String,
}

pub async fn load_report(
    pool: &PgPool,
    report_id: i64,
    time: &TimeContext,
) -> anyhow::Result<ReportCard> {
    let row = sqlx::query(
        r#"
        select
            report.id, report.chat_id, report.message_id,
            report.reporter_user_id, report.reported_user_id, report.reason,
            report.target_text, report.target_media,
            report.target_reply_to_message_id, report.target_created_at,
            report.reporter_snapshot, report.target_snapshot, report.resolution,
            profile.username as profile_username,
            profile.profile_photo_file_id,
            profile.first_name as profile_first_name,
            profile.last_name as profile_last_name,
            profile.is_bot as profile_is_bot,
            profile.is_premium as profile_is_premium,
            profile.language_code as profile_language_code,
            profile.bio as profile_bio,
            profile.personal_channel_title,
            profile.personal_channel_username,
            profile.personal_channel_has_adult_links,
            chat_user.first_seen_at,
            chat_user.last_seen_at,
            chat_user.message_count,
            chat_user.reply_count,
            chat_user.link_count,
            chat_user.media_count,
            chat_user.is_spammer,
            chat_user.spam_score,
            chat_user.spam_type,
            chat_user.spam_reason,
            chat_user.spam_types,
            chat_user.spam_profile_labels,
            chat_user.member_status,
            chat_user.is_admin,
            chat_user.is_present,
            chat_user.member_observed_at,
            audit.analyzed_at as audit_analyzed_at,
            audit.risk_score as audit_risk_score,
            audit.risk_level as audit_risk_level,
            audit.primary_risk_class as audit_primary_risk_class,
            audit.risk_labels as audit_risk_labels,
            audit.risk_reasons as audit_risk_reasons
        from telegram_reports report
        left join telegram_user_profiles profile
          on profile.telegram_user_id = report.reported_user_id
        left join telegram_chat_users chat_user
          on chat_user.chat_id = report.chat_id
         and chat_user.telegram_user_id = report.reported_user_id
        left join lateral (
            select analyzed_at, risk_score, risk_level, primary_risk_class,
                   risk_labels, risk_reasons
            from telegram_new_user_profile_audits
            where chat_id = report.chat_id
              and telegram_user_id = report.reported_user_id
            order by analyzed_at desc
            limit 1
        ) audit on true
        where report.id = $1
        "#,
    )
    .bind(report_id)
    .fetch_one(pool)
    .await?;

    let resolution = match row.get::<String, _>("resolution").as_str() {
        "accepted" => ReportResolution::Accepted,
        "rejected" => ReportResolution::Rejected,
        _ => ReportResolution::Pending,
    };
    let card = ReportCard {
        id: row.get("id"),
        chat_id: row.get("chat_id"),
        message_id: row.get("message_id"),
        reporter_user_id: row.get("reporter_user_id"),
        reported_user_id: row.get("reported_user_id"),
        reason: row.get("reason"),
        target_text: row.get("target_text"),
        target_media: row.get("target_media"),
        target_reply_to_message_id: row.get("target_reply_to_message_id"),
        target_created_at: row.get("target_created_at"),
        reporter_snapshot: row.get("reporter_snapshot"),
        target_snapshot: row.get("target_snapshot"),
        resolution,
        profile_username: row.get("profile_username"),
        profile_photo_file_id: row.get("profile_photo_file_id"),
        profile_first_name: row.get("profile_first_name"),
        profile_last_name: row.get("profile_last_name"),
        profile_is_bot: row.get("profile_is_bot"),
        profile_is_premium: row.get("profile_is_premium"),
        profile_language_code: row.get("profile_language_code"),
        profile_bio: row.get("profile_bio"),
        personal_channel_title: row.get("personal_channel_title"),
        personal_channel_username: row.get("personal_channel_username"),
        personal_channel_has_adult_links: row.get("personal_channel_has_adult_links"),
        first_seen_at: row.get("first_seen_at"),
        last_seen_at: row.get("last_seen_at"),
        message_count: row.get("message_count"),
        reply_count: row.get("reply_count"),
        link_count: row.get("link_count"),
        media_count: row.get("media_count"),
        is_spammer: row.get("is_spammer"),
        spam_score: row.get("spam_score"),
        spam_type: row.get("spam_type"),
        spam_reason: row.get("spam_reason"),
        spam_types: row.get("spam_types"),
        spam_profile_labels: row.get("spam_profile_labels"),
        member_status: row.get("member_status"),
        is_admin: row.get("is_admin"),
        is_present: row.get("is_present"),
        member_observed_at: row.get("member_observed_at"),
        audit_analyzed_at: row.get("audit_analyzed_at"),
        audit_risk_score: row.get("audit_risk_score"),
        audit_risk_level: row.get("audit_risk_level"),
        audit_primary_risk_class: row.get("audit_primary_risk_class"),
        audit_risk_labels: row.get("audit_risk_labels"),
        audit_risk_reasons: row.get("audit_risk_reasons"),
        profile_summary: String::new(),
        activity_summary: String::new(),
        spam_summary: String::new(),
    };
    Ok(card.with_summaries(time))
}

impl ReportCard {
    /// D9: сводки считаются при загрузке DTO, renderer только форматирует
    /// (и обрезает под диалект).
    pub fn with_summaries(mut self, time: &TimeContext) -> Self {
        let profile = profile_summary(&self);
        let activity = activity_summary(&self, time);
        let spam = spam_summary(&self, time);
        self.profile_summary = profile;
        self.activity_summary = activity;
        self.spam_summary = spam;
        self
    }
}

fn profile_summary(card: &ReportCard) -> String {
    let mut values = Vec::new();
    if let Some(username) = card.profile_username.as_deref() {
        values.push(format!("@{username}"));
    }
    if card
        .profile_is_bot
        .or_else(|| card.target_snapshot.get("is_bot").and_then(Value::as_bool))
        == Some(true)
    {
        values.push("бот".to_owned());
    }
    if card.profile_is_premium == Some(true) {
        values.push("премиум".to_owned());
    }
    if let Some(language) = card.profile_language_code.as_deref() {
        values.push(format!("язык: {language}"));
    }
    if let Some(status) = card.member_status.as_deref() {
        values.push(format!("статус: {}", human_member_status(status)));
    }
    if card.is_admin == Some(true) {
        values.push("админ".to_owned());
    }
    if let Some(bio) = card.profile_bio.as_deref() {
        values.push(format!("описание: {}", truncate(bio, 180)));
    }
    if card.personal_channel_has_adult_links == Some(true) {
        values.push("ссылки 18+ в личном канале".to_owned());
    }
    if let Some(title) = card.personal_channel_title.as_deref() {
        values.push(format!("канал: {}", truncate(title, 100)));
    }
    if let Some(username) = card.personal_channel_username.as_deref() {
        values.push(format!("имя канала: @{username}"));
    }
    if let Some(is_present) = card.is_present {
        values.push(if is_present {
            "сейчас в чате".to_owned()
        } else {
            "сейчас не в чате".to_owned()
        });
    }
    if values.is_empty() {
        "данных профиля нет".to_owned()
    } else {
        values.join(" · ")
    }
}

fn count_or_no_data(value: Option<i64>) -> String {
    value.map_or_else(|| "нет данных".to_owned(), |value| value.to_string())
}

fn activity_summary(card: &ReportCard, time: &TimeContext) -> String {
    // D10: неизвестный счётчик (None) не является измеренным нулём.
    let messages = count_or_no_data(card.message_count);
    let replies = count_or_no_data(card.reply_count);
    let links = count_or_no_data(card.link_count);
    let media = count_or_no_data(card.media_count);
    format!(
        "сообщений: {messages}, ответов: {replies}, ссылок: {links}, медиа: {media}; первое появление: {}; последнее сообщение: {}; статус наблюдался: {}",
        card.first_seen_at
            .map(|value| format_time_fallback(value, time))
            .unwrap_or_else(|| "нет".to_owned()),
        card.last_seen_at
            .map(|value| format_time_fallback(value, time))
            .unwrap_or_else(|| "нет".to_owned()),
        card.member_observed_at
            .map(|value| format_time_fallback(value, time))
            .unwrap_or_else(|| "нет".to_owned()),
    )
}

fn spam_summary(card: &ReportCard, time: &TimeContext) -> String {
    let mut values = Vec::new();
    if card.is_spammer == Some(true) {
        values.push("уже отмечен как спамер".to_owned());
    }
    if let Some(score) = card.spam_score {
        values.push(format!("оценка спама: {score}"));
    }
    if let Some(kind) = card.spam_type.as_deref() {
        values.push(format!("тип: {}", human_spam_type(kind)));
    }
    if let Some(reason) = card.spam_reason.as_deref() {
        values.push(format!("причина {}", truncate(reason, 160)));
    }
    if let Some(types) = compact_json(card.spam_types.as_ref(), 180) {
        values.push(format!("типы {types}"));
    }
    if let Some(labels) = compact_json(card.spam_profile_labels.as_ref(), 180) {
        values.push(format!("метки профиля: {labels}"));
    }
    if let Some(score) = card.audit_risk_score {
        let analyzed_at = card
            .audit_analyzed_at
            .map(|value| format!(" @{}", format_time_fallback(value, time)))
            .unwrap_or_default();
        values.push(format!(
            "аудит: {score}/100, риск {}{}",
            card.audit_risk_level
                .as_deref()
                .map(human_risk_level)
                .unwrap_or("неизвестен"),
            analyzed_at
        ));
    }
    if let Some(class) = card.audit_primary_risk_class.as_deref() {
        values.push(format!("класс риска: {}", human_risk_class(class)));
    }
    if let Some(labels) =
        compact_humanized_array(card.audit_risk_labels.as_ref(), 240, human_audit_label)
    {
        values.push(format!("сигналы: {labels}"));
    }
    if let Some(reasons) =
        compact_humanized_array(card.audit_risk_reasons.as_ref(), 320, human_audit_reason)
    {
        values.push(format!("основания: {reasons}"));
    }
    if values.is_empty() {
        "сохранённых антиспам-сигналов нет".to_owned()
    } else {
        values.join(" · ")
    }
}

fn human_json_leaf(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(_) => value.to_string(),
        Value::Bool(true) => "да".to_owned(),
        Value::Bool(false) => "нет".to_owned(),
        Value::Null => "—".to_owned(),
        Value::Array(_) | Value::Object(_) => "…".to_owned(),
    }
}

pub(crate) fn compact_json(value: Option<&Value>, max_chars: usize) -> Option<String> {
    let value = value?;
    if value.is_null()
        || matches!(value, Value::Array(items) if items.is_empty())
        || matches!(value, Value::Object(items) if items.is_empty())
    {
        return None;
    }
    let rendered = match value {
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .take(6)
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .join(", "),
        // D11: object maps (e.g. spam type -> count) render as human
        // "key: value" pairs, never as raw JSON.
        Value::Object(items) => {
            let mut rendered = items
                .iter()
                .take(6)
                .map(|(key, value)| format!("{key}: {}", human_json_leaf(value)))
                .collect::<Vec<_>>();
            if items.len() > 6 {
                rendered.push(format!("… (+{})", items.len() - 6));
            }
            rendered.join(", ")
        }
        Value::String(text) => text.clone(),
        Value::Number(_) | Value::Bool(_) => value.to_string(),
        _ => return None,
    };
    (!rendered.trim().is_empty()).then(|| truncate(&rendered, max_chars))
}

fn compact_humanized_array(
    value: Option<&Value>,
    max_chars: usize,
    humanize: fn(&str) -> String,
) -> Option<String> {
    let items = value?.as_array()?;
    let rendered = items
        .iter()
        .filter_map(Value::as_str)
        .take(8)
        .map(humanize)
        .collect::<Vec<_>>()
        .join(" · ");
    (!rendered.is_empty()).then(|| truncate(&rendered, max_chars))
}

fn human_member_status(status: &str) -> &str {
    match status {
        "creator" => "создатель",
        "administrator" => "администратор",
        "member" => "участник",
        "restricted" => "ограничен",
        "left" => "вышел",
        "kicked" => "заблокирован",
        _ => status,
    }
}

fn human_spam_type(kind: &str) -> String {
    match kind {
        "adult_personal_channel_promo" => "реклама 18+ в личном канале".to_owned(),
        "foreign_invite_link_spam" => "спам через ссылку-приглашение".to_owned(),
        "llm_profile_bait" => "подозрительный профиль".to_owned(),
        "promo_dm_bait" => "приманка в личные сообщения".to_owned(),
        "link_dropper" => "распространение ссылок".to_owned(),
        "fresh_account_risk" => "риск нового аккаунта".to_owned(),
        _ => humanize_identifier(kind),
    }
}

fn human_risk_level(level: &str) -> &str {
    match level {
        "high" => "высокий",
        "medium" => "средний",
        "low" => "низкий",
        _ => level,
    }
}

fn human_risk_class(class: &str) -> String {
    match class {
        "adult_personal_channel_promo" => "реклама 18+ в личном канале".to_owned(),
        "foreign_invite_link_spam" => "спам через ссылку-приглашение".to_owned(),
        "llm_profile_bait" => "подозрительный профиль".to_owned(),
        "promo_dm_bait" => "приманка в личные сообщения".to_owned(),
        "link_dropper" => "распространение ссылок".to_owned(),
        "fresh_account_risk" => "риск нового аккаунта".to_owned(),
        _ => humanize_identifier(class),
    }
}

fn human_audit_label(label: &str) -> String {
    match label {
        "recent_high_telegram_id" => "очень свежий Telegram ID".to_owned(),
        "single_message_account" => "первое и единственное сообщение".to_owned(),
        "very_new_to_chat" => "недавно появился в чате".to_owned(),
        "only_channel_post_comments" => "комментирует только посты канала".to_owned(),
        "reply_to_channel_post_not_comment" => {
            "отвечает прямо на пост, а не на комментарий".to_owned()
        }
        "personal_channel_attached" => "подключён личный канал".to_owned(),
        "personal_channel_external_link" => "в личном канале есть внешняя ссылка".to_owned(),
        "personal_channel_adult_links" => "в личном канале есть ссылки 18+".to_owned(),
        "personal_channel_invite_link" => "в личном канале есть ссылка-приглашение".to_owned(),
        "recent_personal_channel_id" => "очень свежий ID личного канала".to_owned(),
        "short_burst_account" => "несколько сообщений за короткое время".to_owned(),
        "chat_message_has_link" => "в сообщении есть ссылка".to_owned(),
        "invite_link_from_new_user" => "новый пользователь отправил ссылку-приглашение".to_owned(),
        "foreign_invite_link_message" => "ссылка-приглашение с иностранным текстом".to_owned(),
        "username_random_suffix" => "username похож на автоматически созданный".to_owned(),
        "username_many_digits" => "в username много цифр".to_owned(),
        "missing_profile_photo" => "нет видимой аватарки".to_owned(),
        "duplicate_message_text" => "повторяются одинаковые сообщения".to_owned(),
        "duplicate_message_texture" => "повторяется структура сообщений".to_owned(),
        "similar_message_texture" => "сообщения необычно похожи".to_owned(),
        "only_replies_or_comments" => "пишет только в ответах и комментариях".to_owned(),
        "reply_to_bot_comment" => "ответил в ветке комментария бота".to_owned(),
        "very_short_bio" => "очень короткое описание профиля".to_owned(),
        "explicit_adult_promo_bio" => "описание профиля рекламирует сервис 18+".to_owned(),
        "profile_bio_subscription_invite_offer" => {
            "описание профиля рекламирует платную подписку".to_owned()
        }
        "not_present_in_chat" => "пользователь больше не в чате".to_owned(),
        "mixed_script_profile_homoglyphs" => {
            "в имени смешаны похожие латинские и кириллические буквы".to_owned()
        }
        "atypical_feminine_first_name" => "нетипичный для чата женский шаблон имени".to_owned(),
        "display_name_reused_by_spammers" => "имя встречалось у спамеров".to_owned(),
        "username_reused_by_spammers" => "username встречался у спамеров".to_owned(),
        "display_name_reused_by_mixed_labels" => {
            "имя встречалось у разных типов пользователей".to_owned()
        }
        "username_reused_by_mixed_labels" => {
            "username встречался у разных типов пользователей".to_owned()
        }
        "display_name_reused_by_confirmed_normal" => {
            "имя встречалось только у обычных пользователей".to_owned()
        }
        "username_reused_by_confirmed_normal" => {
            "username встречался только у обычных пользователей".to_owned()
        }
        "display_name_reused_by_new_accounts" => {
            "имя повторяется у других новых аккаунтов".to_owned()
        }
        "username_reused_by_new_accounts" => {
            "username повторяется у других новых аккаунтов".to_owned()
        }
        _ => humanize_identifier(label),
    }
}

fn human_audit_reason(reason: &str) -> String {
    match reason {
        "Only one observed chat message" => "в чате замечено только одно сообщение".to_owned(),
        "Few messages concentrated in a short window" => {
            "несколько сообщений отправлены за короткое время".to_owned()
        }
        "New user posted a link" => "новый пользователь отправил ссылку".to_owned(),
        "New user posted a Telegram invite link with foreign/CJK text" => {
            "новый пользователь отправил ссылку-приглашение с иностранным текстом".to_owned()
        }
        "Very new user posted a Telegram invite link" => {
            "очень новый пользователь отправил ссылку-приглашение".to_owned()
        }
        "Telegram user id is in the recent high-id range observed by the bot" => {
            "Telegram ID попадает в недавно наблюдавшийся высокий диапазон".to_owned()
        }
        "New user only comments under channel posts" => {
            "новый пользователь комментирует только посты канала".to_owned()
        }
        "New user replies directly to a channel post, not another comment" => {
            "новый пользователь отвечает прямо на пост канала, а не на комментарий".to_owned()
        }
        "User was first seen in this chat less than six hours ago" => {
            "пользователь впервые замечен в чате менее шести часов назад".to_owned()
        }
        "User was first seen in this chat less than a day ago" => {
            "пользователь впервые замечен в чате менее суток назад".to_owned()
        }
        "User has an attached personal channel" => {
            "у пользователя подключён личный канал".to_owned()
        }
        "Attached personal channel id is in a very high range" => {
            "ID личного канала попадает в очень высокий диапазон".to_owned()
        }
        "Attached personal channel contains adult/invite promo links" => {
            "в личном канале есть ссылки 18+ или приглашения".to_owned()
        }
        "Attached personal channel contains Telegram invite links" => {
            "в личном канале есть ссылки-приглашения Telegram".to_owned()
        }
        "Attached personal channel contains an external link" => {
            "в личном канале есть внешняя ссылка".to_owned()
        }
        "No visible profile photo via Bot API" => "через Bot API не видна аватарка".to_owned(),
        "Very short bio on a new account" => "у нового аккаунта очень короткое описание".to_owned(),
        "Profile name mixes Latin and Cyrillic look-alike letters" => {
            "в имени смешаны похожие латинские и кириллические буквы".to_owned()
        }
        "New user appears only in comment/reply contexts, not as normal chat participant" => {
            "новый пользователь появляется только в комментариях и ответах".to_owned()
        }
        "New user replied to a bot first-comment thread" => {
            "новый пользователь ответил в ветке первого комментария бота".to_owned()
        }
        "Replying to an existing comment is strong evidence of genuine chat participation" => {
            "ответ на существующий комментарий — сильный признак обычного участия в чате".to_owned()
        }
        _ => "дополнительный сигнал аудита".to_owned(),
    }
}

fn humanize_identifier(value: &str) -> String {
    value.replace(['_', '-'], " ")
}

/// Localized fallback text (instance render timezone) for embedding in
/// composite summary strings that cannot carry tg-time markup.
fn format_time_fallback(value: chrono::DateTime<chrono::Utc>, time: &TimeContext) -> String {
    DateTimeToken::instant_in_unix(time, value.timestamp(), DateTimeFormat::DateTime)
        .expect("report timestamp must fit into a Telegram timestamp")
        .normalized()
        .fallback_text
        .clone()
}

pub(crate) fn truncate(value: &str, max_chars: usize) -> String {
    let value = value.trim();
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    value
        .chars()
        .take(max_chars.saturating_sub(1))
        .chain(['…'])
        .collect()
}
