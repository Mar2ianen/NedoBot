use crate::features::stats::document::{Kv, Section};
use crate::features::stats::render_html::{
    human_comment_preview, message_preview, message_url, user_or_message_link,
};
use crate::features::stats::strings::StatsStrings;
use crate::features::stats::types::{
    ChatStatsReportData, TopMessagesReportData, TopReactedReportData, TopWordReportData,
    UserStatsReportData,
};
use crate::telegram::html::{Html, truncate_text};
use crate::telegram::render::escape_html;
use teloxide::utils::time::{DateTimeFormat, DateTimeToken, TimeContext};

use teloxide_statistics::sentiment::SentimentCounts;

fn rich_sentiment_value(
    counts: &SentimentCounts,
    positivity: Option<f64>,
    strings: &StatsStrings,
) -> String {
    let mut value = format!(
        "👍 {} / 👎 {} / 🤔 {}",
        counts.positive, counts.negative, counts.undefined,
    );
    if counts.unknown > 0 {
        value.push_str(&format!(" / ? {}", counts.unknown));
    }
    if let Some(positivity) = positivity {
        value.push_str(&format!(
            " ({} {:.0}%)",
            strings.sentiment_positive,
            positivity * 100.0
        ));
    }
    value
}

pub fn chat_stats(
    data: &ChatStatsReportData,
    discussion_chat_id: i64,
    time: &TimeContext,
    strings: &StatsStrings,
) -> String {
    let summary = &data.summary;
    let derived = data.derived_metrics();
    let period_start = DateTimeToken::instant_in_unix(
        time,
        summary.start_at.timestamp(),
        DateTimeFormat::DateTime,
    )
    .expect("Postgres timestamptz must fit into a Telegram timestamp")
    .to_html();
    let summary_section = Section {
        title: None,
        rows: vec![
            crate::features::stats::document::Kv {
                label: strings.period_since,
                value: period_start,
            },
            crate::features::stats::document::Kv {
                label: strings.messages,
                value: bold_num(summary.messages),
            },
            crate::features::stats::document::Kv {
                label: strings.active_users,
                value: bold_num(summary.active_users),
            },
            crate::features::stats::document::Kv {
                label: strings.replies,
                value: bold_num(summary.replies),
            },
            crate::features::stats::document::Kv {
                label: strings.links,
                value: bold_num(summary.links),
            },
            crate::features::stats::document::Kv {
                label: strings.media,
                value: bold_num(summary.media),
            },
            crate::features::stats::document::Kv {
                label: strings.channel_posts,
                value: bold_num(summary.channel_posts),
            },
            crate::features::stats::document::Kv {
                label: strings.bot_comments,
                value: bold_num(summary.bot_comments),
            },
            crate::features::stats::document::Kv {
                label: strings.bot_replies,
                value: bold_num(summary.replies_to_bot),
            },
            crate::features::stats::document::Kv {
                label: strings.sentiment_mood,
                value: rich_sentiment_value(
                    &data.reaction_sentiment,
                    derived.sentiment_positivity,
                    strings,
                ),
            },
            crate::features::stats::document::Kv {
                label: strings.reaction_additions,
                value: bold_num(summary.reaction_additions),
            },
            crate::features::stats::document::Kv {
                label: strings.messages_with_reaction_count_update,
                value: bold_num(summary.messages_with_reaction_count_update),
            },
            crate::features::stats::document::Kv {
                label: strings.bot_comment_reactions,
                value: bold_num(summary.bot_comment_reactions),
            },
            crate::features::stats::document::Kv {
                label: strings.joins_leaves,
                value: format!("{} / {}", bold_num(summary.joins), bold_num(summary.leaves)),
            },
            crate::features::stats::document::Kv {
                label: strings.per_active,
                value: match derived.per_active {
                    Some(value) => format!("{value:.1}"),
                    None => strings.not_available.to_string(),
                },
            },
            crate::features::stats::document::Kv {
                label: strings.reply_share,
                value: match derived.reply_share {
                    Some(share) => format!("{:.0}%", share * 100.0),
                    None => strings.not_available.to_string(),
                },
            },
            crate::features::stats::document::Kv {
                label: strings.active_by_day,
                value: data.daily_activity_summary.map_or_else(
                    || strings.not_available.to_string(),
                    |summary| {
                        format!(
                            "{} {:.0}, {} {}",
                            strings.avg_word,
                            summary.average_users,
                            strings.max_word,
                            summary.max_users
                        )
                    },
                ),
            },
            crate::features::stats::document::Kv {
                label: strings.returns,
                value: {
                    let part = |value: Option<f64>| match value {
                        Some(rate) => format!("{:.0}%", rate * 100.0),
                        None => strings.not_available.to_string(),
                    };
                    format!(
                        "D+1 {}, D+7 {}, D+30 {}",
                        part(data.retention.d1),
                        part(data.retention.d7),
                        part(data.retention.d30)
                    )
                },
            },
            crate::features::stats::document::Kv {
                label: strings.engagement,
                value: match derived.engagement_rate {
                    Some(rate) => format!("{:.1}%", rate * 100.0),
                    None => strings.not_available.to_string(),
                },
            },
        ],
    };
    let summary_table = table_no_header(
        &summary_section
            .emit_rich_rows()
            .into_iter()
            .map(|row| vec![row[0].clone(), row[1].clone()])
            .collect::<Vec<_>>(),
    );
    let attraction = table(
        &[strings.window_col, strings.average_col],
        &[
            vec![
                strings.minutes_5.into(),
                format!(
                    "<strong>{}</strong> {}",
                    escape_html(&data.attraction.messages_5m),
                    strings.messages_unit
                ),
            ],
            vec![
                strings.minutes_30.into(),
                format!(
                    "<strong>{}</strong> {}",
                    escape_html(&data.attraction.messages_30m),
                    strings.messages_unit
                ),
            ],
            vec![
                strings.hours_24.into(),
                format!(
                    "<strong>{}</strong> {}",
                    escape_html(&data.attraction.messages_24h),
                    strings.messages_unit
                ),
            ],
            vec![
                strings.people_30m.into(),
                format!(
                    "<strong>{}</strong>",
                    escape_html(&data.attraction.users_30m)
                ),
            ],
        ],
    );
    let no_data = format!("<p>{}</p>", strings.no_data);
    let top_users = if data.top_users.is_empty() {
        no_data.clone()
    } else {
        data.top_users
            .iter()
            .enumerate()
            .map(|(index, row)| {
                format!(
                    "<details open><summary><strong>{}.</strong> {}</summary>{}</details>",
                    index + 1,
                    user_link(&row.username, row.user.user_id, &row.user.display_name),
                    table_no_header(&[
                        vec![strings.messages.into(), bold_num(row.messages)],
                        vec![strings.row_reply.into(), row.replies.to_string()],
                        vec![strings.links.into(), row.links.to_string()],
                        vec![strings.media.into(), row.media.to_string()],
                    ]),
                )
            })
            .collect::<Vec<_>>()
            .join("")
    };
    let comments = if data.bot_comments.is_empty() {
        no_data.clone()
    } else {
        table(
            &[
                strings.col_post,
                strings.col_window_30m,
                strings.comments_table_reply,
                strings.comments_table_reactions,
                strings.comments_table_comment,
            ],
            &data
                .bot_comments
                .iter()
                .map(|row| {
                    vec![
                        Html::link(
                            format!("#{}", row.source_message_id),
                            message_url(discussion_chat_id, row.source_message_id),
                        )
                        .into_string(),
                        row.messages_30m
                            .map(bold_num)
                            .unwrap_or_else(|| strings.not_available.to_string()),
                        row.direct_replies
                            .map(bold_num)
                            .unwrap_or_else(|| strings.not_available.to_string()),
                        row.reactions.to_string(),
                        escape_html(&truncate_text(
                            &human_comment_preview(&row.response, strings),
                            120,
                        )),
                    ]
                })
                .collect::<Vec<_>>(),
        )
    };
    format!(
        "<h1>{} {}</h1><details open><summary>{}</summary>{}</details><details open><summary>{}</summary>{}</details><details open><summary>{}</summary>{}</details><details><summary>{}</summary>{}</details>",
        strings.report_title,
        escape_html(strings.period_title(data.period)),
        strings.details_summary,
        summary_table,
        strings.details_attraction,
        attraction,
        strings.details_top_users,
        top_users,
        strings.details_bot_comments,
        comments,
    )
}

pub fn top_messages(data: &TopMessagesReportData, strings: &StatsStrings) -> String {
    ranked_users(data, strings.top_writers, strings)
}

pub fn bottom_messages(data: &TopMessagesReportData, strings: &StatsStrings) -> String {
    ranked_users(data, strings.quiet_ones, strings)
}

pub fn top_word(data: &TopWordReportData, strings: &StatsStrings) -> String {
    if data.users.is_empty() {
        return format!("<p>{}</p>", strings.no_data);
    }
    let rows = data
        .users
        .iter()
        .enumerate()
        .map(|(index, row)| {
            vec![
                (index + 1).to_string(),
                user_link(&row.username, row.user.user_id, &row.user.display_name),
                format!("{} {}", bold_num(row.occurrences), strings.word_occurrences),
            ]
        })
        .collect::<Vec<_>>();
    table_no_header(&rows)
}

fn ranked_users(data: &TopMessagesReportData, title: &str, strings: &StatsStrings) -> String {
    if data.users.is_empty() {
        return format!(
            "<h1>{title}</h1><p>{}; {}; {}</p><p>{}</p>",
            strings.all_time, strings.latest_snapshot, strings.ranked_scope, strings.no_data
        );
    }
    let mut details = Vec::new();
    let rows = data
        .users
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let link = user_link(&row.username, row.user.user_id, &row.user.display_name);
            details.push(vec![
                link.clone(),
                row.activity.replies.to_string(),
                format!("{} / {}", row.activity.media, row.activity.voices),
                row.activity.links.to_string(),
            ]);
            vec![
                (index + 1).to_string(),
                link,
                bold_num(row.activity.messages),
                row.activity.reactions_received.to_string(),
            ]
        })
        .collect::<Vec<_>>();
    format!(
        "<h1>{title}</h1><p>{}; {}; {}</p>{}<details><summary>{}</summary>{}</details>",
        strings.all_time,
        strings.latest_snapshot,
        strings.ranked_scope,
        table(
            &[
                strings.col_number,
                strings.col_who,
                strings.col_messages_short,
                strings.col_reactions
            ],
            &rows
        ),
        strings.details_extra,
        table(
            &[
                strings.col_who,
                strings.comments_table_reply,
                strings.col_media_voice,
                strings.col_links
            ],
            &details
        ),
    )
}

pub fn top_reacted(
    data: &TopReactedReportData,
    discussion_chat_id: i64,
    strings: &StatsStrings,
) -> String {
    if data.messages.is_empty() {
        return format!(
            "<h1>{}</h1><p>{}</p><p>{}</p>",
            strings.top_reacted_messages, strings.latest_snapshot, strings.no_data
        );
    }
    let mut previews = Vec::new();
    let rows = data
        .messages
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let message_link = Html::link(
                strings.message_link_label,
                message_url(discussion_chat_id, row.message_id),
            )
            .into_string();
            previews.push(vec![
                (index + 1).to_string(),
                message_link.clone(),
                escape_html(&truncate_text(
                    &message_preview(row.text.as_deref(), row.media, strings),
                    120,
                )),
            ]);
            vec![
                (index + 1).to_string(),
                user_or_message_link(
                    &row.username,
                    &row.user.display_name,
                    discussion_chat_id,
                    row.message_id,
                ),
                bold_num(row.total_count),
                message_link,
            ]
        })
        .collect::<Vec<_>>();
    format!(
        "<h1>{}</h1><p>{}</p>{}<details><summary>{}</summary>{}</details>",
        strings.top_reactions_short,
        strings.latest_snapshot,
        table(
            &[
                strings.col_number,
                strings.col_author,
                strings.col_heart,
                strings.col_open
            ],
            &rows
        ),
        strings.details_previews,
        table(
            &[strings.col_number, strings.col_link, strings.col_text],
            &previews
        ),
    )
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
            Some(_) => format!(
                "<h1>{}</h1><p>{}</p>",
                strings.profile_not_found_title, strings.user_not_found_hint
            ),
            None => format!(
                "<h1>{}</h1><p>{}</p>",
                strings.profile_not_found_title, strings.user_target_hint_short
            ),
        };
    };
    let mut profile_rows = vec![Kv {
        label: strings.name_row,
        value: user_link(&data.username, data.user.user_id, &data.user.display_name),
    }];
    profile_rows.push(Kv {
        label: strings.moderation_row,
        value: moderation_summary(&data.moderation, time, strings),
    });
    profile_rows.push(Kv {
        label: strings.membership_row,
        value: escape_html(super::document::membership_summary(
            data.membership_context,
            strings,
        )),
    });
    profile_rows.push(Kv {
        label: strings.status_updated,
        value: escape_html(data.observed_at.as_deref().unwrap_or(strings.no_timestamp)),
    });
    if let Some(tag) = data
        .written_tag
        .as_deref()
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
    {
        profile_rows.push(Kv {
            label: strings.tag_row,
            value: escape_html(tag),
        });
    }
    let top_words = if data.top_words.is_empty() {
        strings.no_timestamp.into()
    } else {
        data.top_words
            .iter()
            .map(|(word, count)| format!("{} ({count})", escape_html(word)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let bio = data
        .bio
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            format!(
                "<section><h3>Bio</h3><p>{}</p></section>",
                escape_html(value)
            )
        })
        .unwrap_or_default();
    // Item 6: Rich user_stats строится через общий document::Section,
    // как chat_stats (раньше — голые vec-таблицы мимо модели).
    let activity_section = Section {
        title: None,
        rows: vec![
            Kv {
                label: strings.messages,
                value: bold_num(data.activity.messages),
            },
            Kv {
                label: strings.row_reply,
                value: bold_num(data.activity.replies),
            },
            Kv {
                label: strings.comments_pair,
                value: format!(
                    "{} / {}",
                    bold_num(data.activity_extras.post_comments),
                    bold_num(data.activity_extras.replies_to_bot)
                ),
            },
            Kv {
                label: strings.links,
                value: bold_num(data.activity.links),
            },
            Kv {
                label: strings.media_voice_pair,
                value: format!(
                    "{} / {}",
                    bold_num(data.activity.media),
                    bold_num(data.activity.voices)
                ),
            },
            Kv {
                label: strings.active_days,
                value: bold_num(data.activity_extras.active_days),
            },
            Kv {
                label: strings.reactions_row,
                value: format!(
                    "{} {} / {} {}",
                    strings.reactions_pair,
                    bold_num(data.activity_extras.reactions_given),
                    strings.received_verb,
                    bold_num(data.activity.reactions_received)
                ),
            },
        ],
    };
    let extra_section = Section {
        title: None,
        rows: vec![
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
            Kv {
                label: strings.frequent_words,
                value: top_words,
            },
        ],
    };
    let profile_section = Section {
        title: None,
        rows: profile_rows,
    };
    format!(
        "<h1>{}</h1><details open><summary>{}</summary>{}</details>{}<details open><summary>{}</summary>{}</details><details><summary>{}</summary>{}</details>",
        escape_html(&data.user.display_name),
        strings.details_main,
        table_no_header(&profile_section.emit_rich_rows()),
        bio,
        strings.details_activity,
        table_no_header(&activity_section.emit_rich_rows()),
        table_no_header(&extra_section.emit_rich_rows()),
        strings.details_extra,
    )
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
        "{}; {}: {}/3",
        restriction, strings.warnings, summary.active_warnings
    )
}

fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut output = String::from("<table bordered striped><tr>");
    for header in headers {
        output.push_str("<th>");
        output.push_str(&escape_html(header));
        output.push_str("</th>");
    }
    output.push_str("</tr>");
    table_rows(&mut output, rows);
    output.push_str("</table>");
    output
}
fn table_no_header(rows: &[Vec<String>]) -> String {
    let mut output = String::from("<table bordered striped>");
    table_rows(&mut output, rows);
    output.push_str("</table>");
    output
}
fn table_rows(output: &mut String, rows: &[Vec<String>]) {
    for row in rows {
        output.push_str("<tr>");
        for cell in row {
            output.push_str("<td>");
            output.push_str(cell);
            output.push_str("</td>");
        }
        output.push_str("</tr>");
    }
}
fn bold_num(value: i64) -> String {
    format!("<strong>{value}</strong>")
}
fn user_link(username: &Option<String>, user_id: i64, display_name: &str) -> String {
    Html::link(
        display_name,
        crate::features::stats::types::profile_url_for(user_id, username.as_deref()),
    )
    .into_string()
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
        TopMessageUser, TopWordReportData, TopWordUser, UserActivity, UserActivityExtras,
        UserModerationSummary, UserPresentation, UserStatsReportData,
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
    fn bottom_ranking_uses_quiet_title() {
        let report = bottom_messages(&ranked_fixture(), &StatsStrings::russian());
        assert!(report.contains("Тихони чата"));
        assert!(!report.contains("Топ пишущих"));
    }

    #[test]
    fn rich_top_word_omits_headings_and_renders_usage_count() {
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
        assert!(report.contains("<strong>12</strong>"));
        assert!(report.contains("вхождений"));
        assert!(!report.contains("<h1>"));
        assert!(!report.contains("<th>"));
        assert!(!report.contains("За всё время"));
    }

    #[test]
    fn rich_user_stats_renders_without_avatar_media() {
        let mut data = UserStatsReportData {
            membership_context: crate::db::membership::MembershipContext::CurrentMember,
            user: UserPresentation {
                user_id: 7,
                display_name: "Артём".to_string(),
                is_bot: false,
                status: None,
                is_admin: false,
                is_present: Some(true),
            },
            username: None,
            bio: None,
            observed_at: None,
            moderation: UserModerationSummary::default(),
            written_tag: None,
            first_seen_at: "сегодня".to_string(),
            last_seen_at: "сегодня".to_string(),
            first_message_id: "1".to_string(),
            last_message_id: "1".to_string(),
            first_seen_days_ago: Some(0),
            last_seen_days_ago: Some(0),
            activity: UserActivity::default(),
            activity_extras: UserActivityExtras {
                active_days: 0,
                reactions_given: 0,
                post_comments: 0,
                replies_to_bot: 0,
            },
            top_words: Vec::new(),
        };

        let report = user_stats(
            Some(&data),
            None,
            -1001932061163,
            &test_time(),
            &StatsStrings::russian(),
        );

        assert!(report.contains("Артём"));
        assert!(!report.contains("<img"));
        data.observed_at = Some("2026-11-24 12:34".into());
        data.written_tag = Some("<tag&>".into());
        data.bio = Some("<bio&>".into());
        data.top_words = vec![("<word&>".into(), 17)];
        let strings = StatsStrings::russian();
        let rich = user_stats(Some(&data), None, -1001, &test_time(), &strings);
        let html = crate::features::stats::render_html::user_stats(
            Some(&data),
            None,
            -1001,
            &test_time(),
            &strings,
        );
        for expected in [
            "2026-11-24 12:34",
            "&lt;tag&amp;&gt;",
            "&lt;bio&amp;&gt;",
            "&lt;word&amp;&gt; (17)",
        ] {
            assert!(rich.contains(expected), "Rich lost {expected}");
            assert!(html.contains(expected), "HTML lost {expected}");
        }
        data.user.status = Some("left".into());
        data.user.is_present = Some(false);
        for (context, expected) in [
            (
                crate::db::membership::MembershipContext::FormerMember,
                "Ранее состоял; сейчас не в чате",
            ),
            (
                crate::db::membership::MembershipContext::NonMemberHistoryUnknown,
                "Не в чате; история вступления неизвестна",
            ),
        ] {
            data.membership_context = context;
            let rich = user_stats(
                Some(&data),
                None,
                -1001,
                &test_time(),
                &StatsStrings::russian(),
            );
            let html = crate::features::stats::render_html::user_stats(
                Some(&data),
                None,
                -1001,
                &test_time(),
                &StatsStrings::russian(),
            );
            assert!(rich.contains(expected) && html.contains(expected));
            assert!(!rich.contains("никогда не вступал") && !html.contains("никогда не вступал"));
        }
    }

    fn golden_check(name: &str, actual: &str, fixture: &str) {
        if std::env::var_os("GOLDEN_DUMP").is_some() {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/features/stats/fixtures")
                .join(name);
            std::fs::write(&path, actual).expect("write golden fixture");
            return;
        }
        assert_eq!(
            actual, fixture,
            "{name} drifted from golden; regenerate consciously via GOLDEN_DUMP=1 cargo test -- golden (then review the fixture diff)"
        );
    }

    fn test_time() -> teloxide::utils::time::TimeContext {
        teloxide::utils::time::TimeContext::from_name("Europe/Moscow")
            .expect("test time zone must be valid")
    }

    fn golden_user_stats() -> UserStatsReportData {
        UserStatsReportData {
            membership_context: crate::db::membership::MembershipContext::CurrentMember,
            user: UserPresentation {
                user_id: 7,
                display_name: "Артём".to_string(),
                is_bot: false,
                status: None,
                is_admin: false,
                is_present: Some(true),
            },
            username: None,
            bio: Some("<bio&>".into()),
            observed_at: Some("2026-11-24 12:34".into()),
            moderation: UserModerationSummary {
                active_restriction: Some("mute".to_string()),
                restriction_expires_at: chrono::DateTime::from_timestamp(1_765_401_600, 0),
                active_warnings: 2,
                unknown_restriction: false,
            },
            written_tag: Some("<tag&>".into()),
            first_seen_at: "сегодня".to_string(),
            last_seen_at: "сегодня".to_string(),
            first_message_id: "1".to_string(),
            last_message_id: "1".to_string(),
            first_seen_days_ago: Some(0),
            last_seen_days_ago: Some(0),
            activity: UserActivity {
                messages: 1240,
                replies: 100,
                links: 10,
                media: 20,
                voices: 3,
                reactions_received: 318,
            },
            activity_extras: UserActivityExtras {
                active_days: 45,
                reactions_given: 96,
                post_comments: 12,
                replies_to_bot: 4,
            },
            top_words: vec![("<word&>".into(), 17)],
        }
    }

    #[test]
    fn userstats_matches_golden_fixtures() {
        let data = golden_user_stats();
        let strings = StatsStrings::russian();
        golden_check(
            "userstats.rich.golden.txt",
            &user_stats(Some(&data), None, -1001, &test_time(), &strings),
            include_str!("fixtures/userstats.rich.golden.txt"),
        );
        golden_check(
            "userstats.html.golden.txt",
            &crate::features::stats::render_html::user_stats(
                Some(&data),
                None,
                -1001,
                &test_time(),
                &strings,
            ),
            include_str!("fixtures/userstats.html.golden.txt"),
        );

        // D5 fixed: both dialects share profile_url_for — a valid username
        // links to t.me, otherwise the tg:// deep link is used.
        let mut named = golden_user_stats();
        named.username = Some("artem".to_string());
        let rich_named = user_stats(Some(&named), None, -1001, &test_time(), &strings);
        let html_named = crate::features::stats::render_html::user_stats(
            Some(&named),
            None,
            -1001,
            &test_time(),
            &strings,
        );
        assert!(rich_named.contains("https://t.me/artem"), "{rich_named}");
        assert!(html_named.contains("https://t.me/artem"), "{html_named}");
        assert!(!html_named.contains("tg://user?id=7"), "{html_named}");

        // Unknown restriction renders the explicit unknown-measure text
        // in both dialects (never "no restrictions").
        let mut unknown = golden_user_stats();
        unknown.moderation.unknown_restriction = true;
        unknown.moderation.active_restriction = None;
        for rendered in [
            user_stats(Some(&unknown), None, -1001, &test_time(), &strings),
            crate::features::stats::render_html::user_stats(
                Some(&unknown),
                None,
                -1001,
                &test_time(),
                &strings,
            ),
        ] {
            assert!(rendered.contains(strings.unknown_measure), "{rendered}");
        }
    }
    fn user_stats_chat(
        data: &ChatStatsReportData,
        strings: &StatsStrings,
        time: &teloxide::utils::time::TimeContext,
    ) -> String {
        chat_stats(data, -1001, time, strings)
    }

    fn golden_chat_stats() -> ChatStatsReportData {
        ChatStatsReportData {
            period: crate::features::stats::types::StatsPeriod::Day,
            summary: crate::features::stats::types::ChatStatsSummary {
                start_at: chrono::DateTime::from_timestamp(1_765_401_600, 0).unwrap(),
                messages: 1240,
                active_users: 40,
                replies: 310,
                links: 25,
                media: 60,
                channel_posts: 3,
                bot_comments: 5,
                replies_to_bot: 4,
                reaction_additions: 318,
                messages_with_reaction_count_update: 90,
                bot_comment_reactions: 12,
                joins: 7,
                leaves: 1,
            },
            attraction: crate::features::stats::types::AttractionMetrics {
                messages_5m: "2".to_string(),
                messages_30m: "9".to_string(),
                messages_24h: "180".to_string(),
                users_30m: "4".to_string(),
            },
            top_users: Vec::new(),
            bot_comments: Vec::new(),
            reaction_sentiment: teloxide_statistics::sentiment::SentimentCounts {
                positive: 120,
                negative: 10,
                undefined: 5,
                unknown: 2,
            },
            daily_active: vec![
                crate::features::stats::types::DailyActive {
                    day: chrono::NaiveDate::from_ymd_opt(2025, 12, 10).unwrap(),
                    users: 35,
                },
                crate::features::stats::types::DailyActive {
                    day: chrono::NaiveDate::from_ymd_opt(2025, 12, 11).unwrap(),
                    users: 40,
                },
            ],
            daily_activity_summary: Some(crate::features::stats::types::DailyActivitySummary {
                average_users: 37.5,
                max_users: 40,
            }),
            retention: crate::features::stats::types::RetentionSummary {
                d1: Some(0.42),
                d7: Some(0.21),
                d30: None,
            },
            member_count: Some(200),
        }
    }

    #[test]
    fn stats_day_matches_golden_fixtures() {
        let data = golden_chat_stats();
        let strings = StatsStrings::russian();
        let time = teloxide::utils::time::TimeContext::from_name("Europe/Moscow")
            .expect("test time zone must be valid");
        golden_check(
            "stats_day.rich.golden.txt",
            &user_stats_chat(&data, &strings, &time),
            include_str!("fixtures/stats_day.rich.golden.txt"),
        );
        golden_check(
            "stats_day.html.golden.txt",
            &crate::features::stats::render_html::chat_stats(&data, -1001, &time, &strings),
            include_str!("fixtures/stats_day.html.golden.txt"),
        );
    }
    fn golden_top_word() -> TopWordReportData {
        TopWordReportData {
            word: "<слово&>".to_string(),
            users: vec![
                TopWordUser {
                    user: UserPresentation {
                        user_id: 7,
                        display_name: "<Имя&>".to_string(),
                        is_bot: false,
                        status: None,
                        is_admin: false,
                        is_present: Some(true),
                    },
                    username: Some("artem".to_string()),
                    occurrences: 12,
                },
                TopWordUser {
                    user: UserPresentation {
                        user_id: 9,
                        display_name: "Без ника".to_string(),
                        is_bot: false,
                        status: None,
                        is_admin: false,
                        is_present: None,
                    },
                    username: None,
                    occurrences: 3,
                },
            ],
        }
    }

    #[test]
    fn topword_matches_golden_fixtures() {
        let data = golden_top_word();
        let strings = StatsStrings::russian();
        golden_check(
            "topword.rich.golden.txt",
            &top_word(&data, &strings),
            include_str!("fixtures/topword.rich.golden.txt"),
        );
        golden_check(
            "topword.html.golden.txt",
            &crate::features::stats::render_html::top_word(&data, &strings),
            include_str!("fixtures/topword.html.golden.txt"),
        );
    }
    #[test]
    fn html_bot_comment_id_links_to_message_like_rich() {
        let mut data = golden_chat_stats();
        data.bot_comments = vec![crate::features::stats::types::BotCommentStats {
            source_message_id: 55,
            response: "ответ".to_string(),
            messages_30m: Some(2),
            direct_replies: Some(1),
            reactions: 3,
        }];
        let strings = StatsStrings::russian();
        let time = test_time();
        let html = crate::features::stats::render_html::chat_stats(&data, -1001, &time, &strings);
        assert!(
            html.contains(r#"<a href="https://t.me/c/1/55">#55</a>"#),
            "{html}"
        );
        let rich = chat_stats(&data, -1001, &time, &strings);
        assert!(
            rich.contains(r#"<a href="https://t.me/c/1/55">#55</a>"#),
            "{rich}"
        );
    }
    #[test]
    fn profile_url_for_validates_usernames() {
        use crate::features::stats::types::profile_url_for;
        assert_eq!(profile_url_for(7, Some("artem")), "https://t.me/artem");
        assert_eq!(profile_url_for(7, Some(" @artem ")), "https://t.me/artem");
        assert_eq!(profile_url_for(7, Some("art")), "tg://user?id=7");
        assert_eq!(profile_url_for(7, Some("bad/name")), "tg://user?id=7");
        assert_eq!(profile_url_for(7, Some("bad name")), "tg://user?id=7");
        assert_eq!(profile_url_for(7, None), "tg://user?id=7");
        assert_eq!(profile_url_for(7, Some("")), "tg://user?id=7");
    }
}
