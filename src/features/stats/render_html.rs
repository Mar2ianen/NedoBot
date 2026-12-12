use crate::features::stats::document::{Kv, Section};
use crate::features::stats::strings::StatsStrings;
use crate::features::stats::types::{
    ChatStatsReportData, MessageMediaPreview, TopMessagesReportData, TopReactedReportData,
    TopWordReportData, UserStatsReportData,
};
use crate::telegram::html::{Html, truncate_text};
use crate::telegram::render::escape_html;
use crate::text::normalize_ai_markers;
use teloxide::utils::time::{DateTimeFormat, DateTimeToken, TimeContext};

use teloxide_statistics::sentiment::SentimentCounts;

fn bold_num(value: i64) -> String {
    format!("<b>{value}</b>")
}

fn sentiment_value(
    counts: &SentimentCounts,
    positivity: Option<f64>,
    strings: &StatsStrings,
) -> String {
    let mut value = format!(
        "👍 {}, 👎 {}, 🤔 {}",
        bold_num(counts.positive as i64),
        bold_num(counts.negative as i64),
        bold_num(counts.undefined as i64),
    );
    if counts.unknown > 0 {
        value.push_str(&format!(
            ", {} {}",
            strings.sentiment_unknown,
            bold_num(counts.unknown as i64)
        ));
    }
    if let Some(positivity) = positivity {
        value.push_str(&format!(
            ", {} <b>{:.0}%</b>",
            strings.sentiment_positive,
            positivity * 100.0
        ));
    }
    value
}

fn per_active_value(per_active: Option<f64>, strings: &StatsStrings) -> String {
    match per_active {
        Some(value) => format!("<b>{value:.1}</b>"),
        None => strings.not_available.to_string(),
    }
}

fn reply_share_value(reply_share: Option<f64>, strings: &StatsStrings) -> String {
    match reply_share {
        Some(share) => format!("<b>{:.0}%</b>", share * 100.0),
        None => strings.not_available.to_string(),
    }
}

fn daily_active_value(
    daily: &[crate::features::stats::types::DailyActive],
    summary: Option<crate::features::stats::types::DailyActivitySummary>,
    strings: &StatsStrings,
) -> String {
    let Some(summary) = summary else {
        return strings.not_available.to_string();
    };
    let mut value = format!(
        "{} <b>{:.0}</b>, {} <b>{}</b>",
        strings.avg_word, summary.average_users, strings.max_word, summary.max_users
    );
    let recent: Vec<String> = daily
        .iter()
        .rev()
        .take(7)
        .rev()
        .map(|day| format!("{}:{}", day.day.format("%d.%m"), day.users))
        .collect();
    if !recent.is_empty() {
        value.push_str(&format!(" ({})", recent.join(", ")));
    }
    value
}

fn retention_value(
    retention: &crate::features::stats::types::RetentionSummary,
    strings: &StatsStrings,
) -> String {
    let part = |value: Option<f64>| match value {
        Some(rate) => format!("<b>{:.0}%</b>", rate * 100.0),
        None => strings.not_available.to_string(),
    };
    format!(
        "D+1 {}, D+7 {}, D+30 {}",
        part(retention.d1),
        part(retention.d7),
        part(retention.d30)
    )
}

fn engagement_value(engagement_rate: Option<f64>, strings: &StatsStrings) -> String {
    match engagement_rate {
        Some(rate) => format!("<b>{:.1}%</b>", rate * 100.0),
        None => strings.not_available.to_string(),
    }
}

pub fn chat_stats(
    data: &ChatStatsReportData,
    discussion_chat_id: i64,
    time: &TimeContext,
    strings: &StatsStrings,
) -> String {
    let summary = &data.summary;
    let derived = data.derived_metrics();
    let attraction = &data.attraction;
    let period_start = DateTimeToken::instant_in_unix(
        time,
        summary.start_at.timestamp(),
        DateTimeFormat::DateTime,
    )
    .expect("Postgres timestamptz must fit into a Telegram timestamp")
    .to_html();
    let mut report = format!(
        "<b>{} {}</b>\n{} {}",
        strings.report_title,
        strings.period_title(data.period),
        strings.period_since,
        period_start,
    );
    let summary_section = Section {
        title: None,
        rows: vec![
            Kv {
                label: strings.messages,
                value: bold_num(summary.messages),
            },
            Kv {
                label: strings.active_users,
                value: bold_num(summary.active_users),
            },
            Kv {
                label: strings.replies,
                value: format!(
                    "{}, {}: {}, {}: {}",
                    bold_num(summary.replies),
                    strings.links,
                    bold_num(summary.links),
                    strings.media,
                    bold_num(summary.media),
                ),
            },
            Kv {
                label: strings.channel_posts,
                value: format!(
                    "{}, {}: {}",
                    bold_num(summary.channel_posts),
                    strings.bot_comments,
                    bold_num(summary.bot_comments),
                ),
            },
            Kv {
                label: strings.bot_replies,
                value: bold_num(summary.replies_to_bot),
            },
            Kv {
                label: strings.reaction_additions,
                value: format!(
                    "{}, {}: {}",
                    bold_num(summary.reaction_additions),
                    strings.messages_with_reaction_count_update,
                    bold_num(summary.messages_with_reaction_count_update),
                ),
            },
            Kv {
                label: strings.bot_comment_reactions,
                value: bold_num(summary.bot_comment_reactions),
            },
            Kv {
                label: strings.joins,
                value: format!(
                    "{}, {}: {}",
                    bold_num(summary.joins),
                    strings.leaves,
                    bold_num(summary.leaves),
                ),
            },
            Kv {
                label: strings.sentiment_mood,
                value: sentiment_value(
                    &data.reaction_sentiment,
                    derived.sentiment_positivity,
                    strings,
                ),
            },
            Kv {
                label: strings.per_active,
                value: per_active_value(derived.per_active, strings),
            },
            Kv {
                label: strings.reply_share,
                value: reply_share_value(derived.reply_share, strings),
            },
            Kv {
                label: strings.active_by_day,
                value: daily_active_value(&data.daily_active, data.daily_activity_summary, strings),
            },
            Kv {
                label: strings.returns,
                value: retention_value(&data.retention, strings),
            },
            Kv {
                label: strings.engagement,
                value: engagement_value(derived.engagement_rate, strings),
            },
        ],
    };
    report.push_str(&format!("\n\n{}", summary_section.emit_html()));
    report.push_str(&format!(
        "\n\n{}: {} <b>{}</b>, {} <b>{}</b>, {} <b>{}</b>, {} <b>{}</b>",
        strings.attraction,
        strings.window_5m,
        escape_html(&attraction.messages_5m),
        strings.window_30m,
        escape_html(&attraction.messages_30m),
        strings.window_24h,
        escape_html(&attraction.messages_24h),
        strings.people_30m,
        escape_html(&attraction.users_30m),
    ));
    if !data.top_users.is_empty() {
        report.push_str(&format!("\n\n<b>{}</b>\n", strings.top_users));
        report.push_str(
            &data
                .top_users
                .iter()
                .map(|row| {
                    format!(
                        "{}: <b>{}</b> {}, {} {}, {} {}, {} {}",
                        row.user.linked_with_known_badges(row.username.as_deref()),
                        row.messages,
                        strings.messages_unit_short,
                        row.replies,
                        strings.replies_unit_short,
                        row.links,
                        strings.links_unit_short,
                        row.media,
                        strings.media_unit_short,
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    if !data.bot_comments.is_empty() {
        report.push_str(&format!("\n\n<b>{}</b>\n", strings.bot_comments_title));
        report.push_str(
            &data
                .bot_comments
                .iter()
                .map(|row| {
                    format!(
                        "{id}: {m30} {u30}, {d} {ru}, {r} {rd}{preview}",
                        id = Html::link(
                            format!("#{}", row.source_message_id),
                            message_url(discussion_chat_id, row.source_message_id)
                        )
                        .into_string(),
                        m30 = row
                            .messages_30m
                            .map(bold_num)
                            .unwrap_or_else(|| strings.not_available.to_string()),
                        u30 = strings.per_30m_unit,
                        d = row
                            .direct_replies
                            .map(bold_num)
                            .unwrap_or_else(|| strings.not_available.to_string()),
                        ru = strings.replies_unit_short,
                        r = row.reactions,
                        rd = strings.reactions_dash,
                        preview = Html::text(truncate_text(
                            &human_comment_preview(&row.response, strings),
                            110
                        ))
                        .into_string(),
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    report
}

pub fn top_messages(data: &TopMessagesReportData, strings: &StatsStrings) -> String {
    ranked_users(data, strings.top_writers, strings)
}

pub fn bottom_messages(data: &TopMessagesReportData, strings: &StatsStrings) -> String {
    ranked_users(data, strings.quiet_ones, strings)
}

pub fn top_word(data: &TopWordReportData, strings: &StatsStrings) -> String {
    if data.users.is_empty() {
        return strings.no_data.to_string();
    }
    let mut report = String::new();
    for (index, row) in data.users.iter().enumerate() {
        if index > 0 {
            report.push_str("\n\n");
        }
        report.push_str(&format!(
            "{}. {}: <b>{}</b> {}",
            index + 1,
            row.user.linked_with_known_badges(row.username.as_deref()),
            row.occurrences,
            strings.word_occurrences,
        ));
    }
    report
}

fn ranked_users(data: &TopMessagesReportData, title: &str, strings: &StatsStrings) -> String {
    let mut report = format!(
        "<b>{title}</b>\n{}; {}; {}.\n",
        strings.all_time, strings.latest_snapshot, strings.ranked_scope
    );
    if data.users.is_empty() {
        report.push_str(&format!("\n{}", strings.no_data));
        return report;
    }
    for (index, row) in data.users.iter().enumerate() {
        report.push_str(&format!(
            "\n{}. {}: <b>{}</b> {}, {} {}, {} {} ({} {}), {} {}, {} {}",
            index + 1,
            row.user.linked_with_known_badges(row.username.as_deref()),
            row.activity.messages,
            strings.messages_unit_short,
            row.activity.replies,
            strings.replies_unit_short,
            row.activity.media,
            strings.media_unit_short,
            row.activity.voices,
            strings.voices,
            row.activity.links,
            strings.links_unit_short,
            row.activity.reactions_received,
            strings.reactions_row,
        ));
    }
    report
}

pub(super) fn user_or_message_link(
    username: &Option<String>,
    display_name: &str,
    chat_id: i64,
    message_id: i32,
) -> String {
    let url = username
        .as_deref()
        .and_then(crate::features::stats::types::valid_telegram_username)
        .map(|username| format!("https://t.me/{username}"))
        .unwrap_or_else(|| message_url(chat_id, message_id));
    Html::link(display_name, url).into_string()
}

fn top_reacted_header(strings: &StatsStrings) -> String {
    format!(
        "<b>{}</b>\n{}\n",
        strings.top_reacted_messages, strings.latest_snapshot
    )
}

fn top_reacted_row(
    index: usize,
    row: &super::types::TopReactedMessage,
    discussion_chat_id: i64,
    strings: &StatsStrings,
) -> String {
    let author_link = user_or_message_link(
        &row.username,
        &row.user.display_name,
        discussion_chat_id,
        row.message_id,
    );
    let message_link = Html::link(
        strings.message_link_label,
        message_url(discussion_chat_id, row.message_id),
    )
    .into_string();
    format!(
        "\n{}. <b>{}</b> - {}: {} ({})",
        index + 1,
        row.total_count,
        author_link,
        Html::text(truncate_text(
            &message_preview(row.text.as_deref(), row.media, strings),
            120
        ))
        .into_string(),
        message_link,
    )
}

pub fn top_reacted(
    data: &TopReactedReportData,
    discussion_chat_id: i64,
    strings: &StatsStrings,
) -> String {
    let mut report = top_reacted_header(strings);
    if data.messages.is_empty() {
        report.push_str(&format!("\n{}", strings.no_data));
    }
    for (index, row) in data.messages.iter().enumerate() {
        report.push_str(&top_reacted_row(index, row, discussion_chat_id, strings));
    }
    report
}

/// Split only between complete ranked rows, preserving rank and both links.
pub fn top_reacted_pages(
    data: &TopReactedReportData,
    discussion_chat_id: i64,
    strings: &StatsStrings,
) -> Vec<String> {
    let header = top_reacted_header(strings);
    let report = top_reacted(data, discussion_chat_id, strings);
    if crate::telegram::html::is_safe_len(&report) {
        return vec![report];
    }

    let mut pages = Vec::new();
    let mut page = header.clone();
    for (index, row) in data.messages.iter().enumerate() {
        let row = top_reacted_row(index, row, discussion_chat_id, strings);
        if page != header
            && page.chars().count() + row.chars().count() > crate::telegram::html::SAFE_TEXT_LIMIT
        {
            pages.push(std::mem::replace(&mut page, header.clone()));
        }
        page.push_str(&row);
    }
    pages.push(page);
    pages
}

pub fn user_stats(
    data: Option<&UserStatsReportData>,
    requested_target: Option<&str>,
    discussion_chat_id: i64,
    time: &TimeContext,
    strings: &StatsStrings,
) -> String {
    let Some(data) = data else {
        return match requested_target
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(_) => strings.user_not_found_hint.to_string(),
            None => strings.user_target_hint.to_string(),
        };
    };
    let mut head = Section {
        title: None,
        rows: vec![
            Kv {
                label: strings.status_updated,
                value: format!(
                    "<code>{}</code>",
                    escape_html(data.observed_at.as_deref().unwrap_or(strings.no_timestamp))
                ),
            },
            Kv {
                label: strings.moderation_row,
                value: moderation_summary(&data.moderation, time, strings),
            },
            Kv {
                label: strings.membership_row,
                value: escape_html(super::document::membership_summary(
                    data.membership_context,
                    strings,
                )),
            },
            Kv {
                label: strings.first_message,
                value: linked_message(
                    discussion_chat_id,
                    &data.first_seen_at,
                    &data.first_message_id,
                    data.first_seen_days_ago,
                    strings,
                ),
            },
            Kv {
                label: strings.last_message,
                value: linked_message(
                    discussion_chat_id,
                    &data.last_seen_at,
                    &data.last_message_id,
                    data.last_seen_days_ago,
                    strings,
                ),
            },
        ],
    };
    if let Some(tag) = data
        .written_tag
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        head.rows.push(Kv {
            label: strings.tag_row,
            value: escape_html(tag),
        });
    }
    if let Some(bio) = data
        .bio
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        head.rows.push(Kv {
            label: "Bio",
            value: escape_html(bio),
        });
    }
    let top_words = if data.top_words.is_empty() {
        strings.no_timestamp.to_string()
    } else {
        data.top_words
            .iter()
            .map(|(word, count)| format!("{} ({count})", escape_html(word)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    head.rows.push(Kv {
        label: strings.frequent_words,
        value: top_words,
    });
    let activity = Section {
        title: None,
        rows: vec![
            Kv {
                label: strings.messages,
                value: bold_num(data.activity.messages),
            },
            Kv {
                label: strings.replies,
                value: bold_num(data.activity.replies),
            },
            Kv {
                label: strings.comments,
                value: bold_num(data.activity_extras.post_comments),
            },
            Kv {
                label: strings.bot_replies,
                value: bold_num(data.activity_extras.replies_to_bot),
            },
            Kv {
                label: strings.links,
                value: format!(
                    "{}, {}: {}, {}: {}",
                    bold_num(data.activity.links),
                    strings.media,
                    bold_num(data.activity.media),
                    strings.voices,
                    bold_num(data.activity.voices),
                ),
            },
            Kv {
                label: strings.active_days,
                value: bold_num(data.activity_extras.active_days),
            },
            Kv {
                label: strings.reactions_given,
                value: bold_num(data.activity_extras.reactions_given),
            },
            Kv {
                label: strings.reactions_received,
                value: bold_num(data.activity.reactions_received),
            },
        ],
    };
    // D4: один заголовок — кликабельное имя (как Rich <h1>), без дубля
    // «Статистика пользователя» перед ним (CARD_STYLE §2).
    let mut report = format!(
        "{}\n",
        data.user.linked_with_badges(data.username.as_deref())
    );
    report.push_str(&head.emit_html());
    report.push_str("\n\n");
    report.push_str(&activity.emit_html());
    report
}

fn moderation_summary(
    summary: &crate::features::stats::types::UserModerationSummary,
    time: &TimeContext,
    strings: &StatsStrings,
) -> String {
    let restriction = if summary.unknown_restriction {
        escape_html(strings.unknown_measure)
    } else if let Some(action) = summary.active_restriction.as_deref() {
        let label = if action == "ban" {
            strings.ban_label
        } else {
            strings.mute_label
        };
        match summary.restriction_expires_at {
            Some(expires_at) => format!(
                "{} {} {}",
                escape_html(label),
                escape_html(strings.until_utc),
                DateTimeToken::instant_in_unix(
                    time,
                    expires_at.timestamp(),
                    DateTimeFormat::DateTime,
                )
                .expect("restriction expiry must fit into a Telegram timestamp")
                .to_html()
            ),
            None => format!("{} {}", escape_html(label), escape_html(strings.forever)),
        }
    } else {
        escape_html(strings.no_active_restrictions)
    };
    format!(
        "{}: {}; {}: {}/3",
        strings.moderation_line, restriction, strings.warnings, summary.active_warnings
    )
}

pub fn message_preview(
    text: Option<&str>,
    media: MessageMediaPreview,
    strings: &StatsStrings,
) -> String {
    if let Some(text) = text.map(str::trim).filter(|value| !value.is_empty()) {
        return normalize_ai_markers(text);
    }
    let media = [
        (media.has_photo, strings.media_photo),
        (media.has_video, strings.media_video),
        (media.has_document, strings.media_file),
        (media.has_audio, strings.media_audio),
        (media.has_voice, strings.media_voice),
        (media.has_sticker, strings.media_sticker),
        (media.has_animation, strings.media_gif),
    ]
    .into_iter()
    .filter_map(|(enabled, label)| enabled.then_some(label))
    .collect::<Vec<_>>();
    if media.is_empty() {
        strings.message_without_text.to_string()
    } else {
        format!("{}: {}", strings.media_prefix, media.join(", "))
    }
}

pub fn human_comment_preview(text: &str, strings: &StatsStrings) -> String {
    normalize_ai_markers(text)
        .replace("{CHAT_LINK}", strings.chat_fallback_label)
        .replace("  ", " ")
        .trim()
        .to_string()
}

pub fn message_url(chat_id: i64, message_id: i32) -> String {
    let internal_chat_id = chat_id
        .to_string()
        .strip_prefix("-100")
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| chat_id.abs().to_string());
    format!("https://t.me/c/{internal_chat_id}/{message_id}")
}

fn linked_message(
    chat_id: i64,
    date_label: &str,
    message_id: &str,
    days_ago: Option<i64>,
    strings: &StatsStrings,
) -> String {
    let label = days_ago.map_or_else(
        || date_label.to_string(),
        |days| format!("{date_label} ({days} {})", strings.days_ago),
    );
    match message_id.parse::<i32>() {
        Ok(message_id) => format!(
            "{} (#<code>{}</code>)",
            Html::link(label, message_url(chat_id, message_id)).into_string(),
            message_id
        ),
        Err(_) => format!(
            "{} (#<code>{}</code>)",
            escape_html(date_label),
            escape_html(message_id)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::stats::strings::StatsStrings;
    use crate::features::stats::types::{
        TopMessageUser, TopWordReportData, TopWordUser, UserActivity, UserPresentation,
    };

    fn ranked_fixture() -> TopMessagesReportData {
        TopMessagesReportData {
            users: vec![TopMessageUser {
                user: UserPresentation {
                    user_id: 7,
                    display_name: "Тихий".to_string(),
                    is_bot: false,
                    status: None,
                    is_admin: false,
                    is_present: None,
                },
                username: None,
                activity: UserActivity {
                    messages: 1,
                    ..Default::default()
                },
            }],
        }
    }

    #[test]
    fn top_reactions_preserve_links_and_ranks_across_pages() {
        let strings = StatsStrings::russian();
        let chat_id = -1001234567890;
        let data = TopReactedReportData {
            messages: (1..=20)
                .map(|id| super::super::types::TopReactedMessage {
                    message_id: id,
                    user: UserPresentation {
                        user_id: i64::from(id),
                        display_name: format!("<author {id}>"),
                        is_bot: false,
                        status: None,
                        is_admin: false,
                        is_present: None,
                    },
                    username: (id % 2 == 0).then(|| format!("author_{id}")),
                    text: Some("&".repeat(120)),
                    media: MessageMediaPreview::default(),
                    total_count: 21 - i64::from(id),
                })
                .collect(),
        };
        let pages = top_reacted_pages(&data, chat_id, &strings);
        let rich = crate::features::stats::render_rich::top_reacted(&data, chat_id, &strings);
        assert!(pages.len() > 1);
        assert!(
            pages
                .iter()
                .all(|page| crate::telegram::html::is_safe_len(page))
        );
        for row in &data.messages {
            let link = message_url(chat_id, row.message_id);
            let author = user_or_message_link(
                &row.username,
                &row.user.display_name,
                chat_id,
                row.message_id,
            );
            let matching: Vec<_> = pages.iter().filter(|page| page.contains(&author)).collect();
            assert_eq!(matching.len(), 1);
            assert!(matching[0].contains(&format!("href=\"{link}\"")));
            assert!(matching[0].contains(&format!("\n{}. <b>", row.message_id)));
            assert!(rich.contains(&author));
            assert!(rich.contains(&format!("href=\"{link}\"")));
        }
    }

    #[test]
    fn bottom_ranking_uses_quiet_title() {
        let report = bottom_messages(&ranked_fixture(), &StatsStrings::russian());
        assert!(report.contains("Тихони чата"));
        assert!(!report.contains("Топ пишущих"));
    }

    #[test]
    fn top_ranking_keeps_loud_title() {
        assert!(top_messages(&ranked_fixture(), &StatsStrings::russian()).contains("Топ пишущих"));
    }

    #[test]
    fn top_word_omits_headings_and_shows_occurrences() {
        let data = TopWordReportData {
            word: "<слово>".to_string(),
            users: vec![TopWordUser {
                user: UserPresentation {
                    user_id: 7,
                    display_name: "Участник".to_string(),
                    is_bot: false,
                    status: None,
                    is_admin: false,
                    is_present: None,
                },
                username: None,
                occurrences: 12,
            }],
        };

        let report = top_word(&data, &StatsStrings::russian());
        assert!(report.contains("<b>12</b> вхождений"));
        assert!(!report.contains("Топ употреблений слова"));
        assert!(!report.contains("За всё время"));
    }
    #[test]
    fn ranked_users_empty_uses_localized_no_data() {
        let data = TopMessagesReportData { users: Vec::new() };
        let en = ranked_users(&data, "Title", &StatsStrings::english());
        assert!(en.contains("No data."), "{en}");
        assert!(!en.contains("Нет данных"), "{en}");
        let ru = ranked_users(&data, "Title", &StatsStrings::russian());
        assert!(ru.contains("Нет данных."), "{ru}");
    }
    #[test]
    fn user_or_message_link_validates_username() {
        let valid = user_or_message_link(&Some("@artem".to_string()), "Имя", -1001, 55);
        assert!(
            valid.contains(r#"<a href="https://t.me/artem">Имя</a>"#),
            "{valid}"
        );
        for raw in ["bad/name", "ab", "", "bad name"] {
            let fallback = user_or_message_link(&Some(raw.to_string()), "Имя", -1001, 55);
            assert!(
                fallback.contains(r#"<a href="https://t.me/c/1/55">Имя</a>"#),
                "{raw}: {fallback}"
            );
        }
        let anonymous = user_or_message_link(&None, "Имя", -1001, 55);
        assert!(anonymous.contains("https://t.me/c/1/55"), "{anonymous}");
    }
}
