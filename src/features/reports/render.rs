use crate::telegram::html::{Html, bold as html_bold, lines};
use serde_json::Value;
use teloxide::{
    types::{
        InlineKeyboardButton, InlineKeyboardMarkup, InputRichBlock,
        InputRichBlockExpandableBlockQuotation, InputRichBlockParagraph,
        InputRichBlockSectionHeading, InputRichMessage, RichText, RichTextBold, RichTextUrl,
    },
    utils::time::{DateTimeFormat, DateTimeToken, TimeContext},
};

use super::repo::{ReportCard, ReportResolution, truncate};

pub fn render_report(card: &ReportCard, time: &TimeContext) -> InputRichMessage {
    let target_name = display_name(
        card.profile_username.as_deref(),
        card.profile_first_name.as_deref(),
        card.profile_last_name.as_deref(),
        &card.target_snapshot,
        card.reported_user_id,
    );
    let reporter_name = display_name_from_snapshot(&card.reporter_snapshot, card.reporter_user_id);
    let target_link = match profile_url(card) {
        Some(url) => linked(target_name.clone(), url),
        None => linked(
            target_name.clone(),
            format!("tg://user?id={}", card.reported_user_id),
        ),
    };
    let message_link = message_url(card.chat_id, card.message_id);
    let mut blocks = vec![InputRichBlock::Heading(InputRichBlockSectionHeading {
        text: RichText::from("🚨 Новый репорт"),
        size: 2,
    })];

    if let Some(message_link) = message_link.as_deref() {
        blocks.push(InputRichBlock::Paragraph(paragraph([linked(
            "↗ Оригинал сообщения",
            message_link.to_owned(),
        )])));
    }

    blocks.extend([
        InputRichBlock::Paragraph(paragraph([
            bold("Цель: "),
            target_link,
            plain(format!(" · id={}", card.reported_user_id)),
        ])),
        InputRichBlock::Paragraph(paragraph([
            bold("Репортёр: "),
            linked(reporter_name, reporter_url(card)),
            plain(format!(" · id={}", card.reporter_user_id)),
        ])),
        InputRichBlock::Paragraph(paragraph([
            bold("Сообщение: "),
            plain(format!("{} · ", card.target_media)),
            format_time_rich(card.target_created_at, time),
        ])),
    ]);

    if let Some(reply_to_message_id) = card.target_reply_to_message_id {
        blocks.push(InputRichBlock::Paragraph(paragraph([
            bold("Ветка: "),
            plain(format!("ответ на сообщение #{reply_to_message_id}")),
        ])));
    }

    if let Some(reason) = (!card.reason.is_empty()).then_some(card.reason.as_str()) {
        blocks.push(InputRichBlock::Paragraph(paragraph([
            bold("Причина: "),
            plain(truncate(reason, 300)),
        ])));
    }

    blocks.push(InputRichBlock::ExpandableBlockquote(
        InputRichBlockExpandableBlockQuotation {
            blocks: vec![InputRichBlock::Paragraph(paragraph([plain(truncate(
                card.target_text
                    .as_deref()
                    .unwrap_or("сообщение без текста"),
                1_500,
            ))]))],
            credit: Some(plain("исходное сообщение")),
        },
    ));

    blocks.push(InputRichBlock::Paragraph(paragraph([
        bold("Профиль: "),
        plain(truncate(&card.profile_summary, 700)),
    ])));
    blocks.push(InputRichBlock::Paragraph(paragraph([
        bold("Активность: "),
        plain(truncate(&card.activity_summary, 350)),
    ])));
    blocks.push(InputRichBlock::Paragraph(paragraph([
        bold("Антиспам: "),
        plain(truncate(&card.spam_summary, 900)),
    ])));

    InputRichMessage::blocks(blocks)
}

/// Compact HTML alternative used when Telegram rejects a rich report payload.
/// Keep this short enough for ordinary sendMessage and escape every profile and
/// message field through the shared HTML builder.
pub fn render_report_html_fallback(card: &ReportCard, time: &TimeContext) -> String {
    let target_name = display_name(
        card.profile_username.as_deref(),
        card.profile_first_name.as_deref(),
        card.profile_last_name.as_deref(),
        &card.target_snapshot,
        card.reported_user_id,
    );
    let reporter_name = display_name_from_snapshot(&card.reporter_snapshot, card.reporter_user_id);
    let target_url =
        profile_url(card).unwrap_or_else(|| format!("tg://user?id={}", card.reported_user_id));

    let mut html = Html::empty();
    html.line(html_bold("🚨 Новый репорт"));
    if let Some(url) = message_url(card.chat_id, card.message_id) {
        html.line(Html::link("↗ Оригинал сообщения", url));
    }
    html.line(lines([
        html_bold("Цель: "),
        Html::link(target_name, target_url),
        Html::text(format!(" · id={}", card.reported_user_id)),
    ]));
    html.line(lines([
        html_bold("Репортёр: "),
        Html::link(reporter_name, reporter_url(card)),
        Html::text(format!(" · id={}", card.reporter_user_id)),
    ]));
    html.line(lines([
        Html::text(format!("Сообщение: {} · ", card.target_media)),
        // tg-time markup generated by the fork time API from a timestamp
        // (fallback text inside is escaped by the fork), safe to splice.
        Html::raw_trusted(format_time_html(card.target_created_at, time)),
    ]));

    if let Some(reason) = (!card.reason.is_empty()).then_some(card.reason.as_str()) {
        html.line(Html::text(format!("Причина: {}", truncate(reason, 180))));
    }
    if let Some(reply_to_message_id) = card.target_reply_to_message_id {
        html.line(Html::text(format!(
            "Ветка: ответ на сообщение #{reply_to_message_id}"
        )));
    }

    let quote = truncate(
        card.target_text
            .as_deref()
            .unwrap_or("сообщение без текста"),
        700,
    );
    html.line(Html::expandable_blockquote(quote));
    html.line(Html::text(format!(
        "Профиль: {}",
        truncate(&card.profile_summary, 350)
    )));
    html.line(Html::text(format!(
        "Активность: {}",
        truncate(&card.activity_summary, 200)
    )));
    html.line(Html::text(format!(
        "Антиспам: {}",
        truncate(&card.spam_summary, 450)
    )));
    html.into_string()
}

pub fn render_report_keyboard(card: &ReportCard) -> InlineKeyboardMarkup {
    let mut rows = Vec::new();
    let mut links = Vec::new();
    if let Some(message_link) = message_url(card.chat_id, card.message_id)
        && let Ok(url) = reqwest::Url::parse(&message_link)
    {
        links.push(InlineKeyboardButton::url("Открыть сообщение", url));
    }
    let target_url = format!("tg://user?id={}", card.reported_user_id);
    if let Ok(url) = reqwest::Url::parse(&target_url) {
        links.push(InlineKeyboardButton::url("Профиль", url));
    }
    if !links.is_empty() {
        rows.push(links);
    }
    match card.resolution {
        ReportResolution::Pending => {
            rows.push(vec![
                InlineKeyboardButton::callback("Спам", format!("report:{}:accept", card.id)),
                InlineKeyboardButton::callback("Не спам", format!("report:{}:reject", card.id)),
            ]);
        }
        ReportResolution::Accepted | ReportResolution::Rejected => {}
    }
    InlineKeyboardMarkup::new(rows)
}

fn message_url(chat_id: i64, message_id: i32) -> Option<String> {
    let internal_id = chat_id.to_string().strip_prefix("-100")?.to_owned();
    Some(format!("https://t.me/c/{internal_id}/{message_id}"))
}

fn paragraph(parts: impl IntoIterator<Item = RichText>) -> InputRichBlockParagraph {
    InputRichBlockParagraph {
        text: RichText::from(parts.into_iter().collect::<Vec<_>>()),
    }
}

fn bold(text: impl Into<String>) -> RichText {
    RichText::from(RichTextBold::new(text.into()))
}

fn plain(text: impl Into<String>) -> RichText {
    RichText::from(text.into())
}

fn linked(text: impl Into<String>, url: String) -> RichText {
    RichText::from(RichTextUrl {
        text: Box::new(plain(text)),
        url,
    })
}

fn username_url(username: &str) -> Option<String> {
    let username = username.trim();
    let valid = (5..=32).contains(&username.len())
        && username
            .bytes()
            .all(|character| character.is_ascii_alphanumeric() || character == b'_');
    valid.then(|| format!("https://t.me/{username}"))
}

fn profile_url(card: &ReportCard) -> Option<String> {
    let username = card
        .profile_username
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| card.target_snapshot.get("username").and_then(Value::as_str))?;
    username_url(username)
}

/// D12: репортёр кликабелен так же, как цель (username из snapshot,
/// иначе tg://user?id=).
fn reporter_url(card: &ReportCard) -> String {
    card.reporter_snapshot
        .get("username")
        .and_then(Value::as_str)
        .and_then(username_url)
        .unwrap_or_else(|| format!("tg://user?id={}", card.reporter_user_id))
}

fn display_name(
    username: Option<&str>,
    first_name: Option<&str>,
    last_name: Option<&str>,
    snapshot: &Value,
    user_id: i64,
) -> String {
    username
        .map(|value| format!("@{value}"))
        .or_else(|| {
            let name = [first_name, last_name]
                .into_iter()
                .flatten()
                .filter(|value| !value.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            (!name.is_empty()).then_some(name)
        })
        .or_else(|| Some(display_name_from_snapshot(snapshot, user_id)))
        .unwrap_or_else(|| format!("user {user_id}"))
}

fn display_name_from_snapshot(snapshot: &Value, user_id: i64) -> String {
    snapshot
        .get("username")
        .and_then(Value::as_str)
        .map(|value| format!("@{value}"))
        .or_else(|| {
            let name = [
                snapshot.get("first_name").and_then(Value::as_str),
                snapshot.get("last_name").and_then(Value::as_str),
            ]
            .into_iter()
            .flatten()
            .filter(|value| !value.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" ");
            (!name.is_empty()).then_some(name)
        })
        .unwrap_or_else(|| format!("user {user_id}"))
}

fn format_time_html(value: chrono::DateTime<chrono::Utc>, time: &TimeContext) -> String {
    DateTimeToken::instant_in_unix(time, value.timestamp(), DateTimeFormat::DateTime)
        .expect("report timestamp must fit into a Telegram timestamp")
        .to_html()
}

/// Typed native-time rich-text segment for typed rich blocks.
fn format_time_rich(value: chrono::DateTime<chrono::Utc>, time: &TimeContext) -> RichText {
    DateTimeToken::instant_in_unix(time, value.timestamp(), DateTimeFormat::DateTime)
        .expect("report timestamp must fit into a Telegram timestamp")
        .to_rich_text()
}

#[cfg(test)]
mod tests {
    fn test_time() -> TimeContext {
        TimeContext::from_name("Europe/Moscow").expect("valid tz")
    }

    use super::*;
    use proptest::{
        prelude::*,
        test_runner::{Config, RngSeed, TestRunner},
    };
    use serde_json::json;
    use teloxide::ValidateWith;

    fn card() -> ReportCard {
        ReportCard {
            id: 42,
            chat_id: -100123,
            message_id: 7,
            reporter_user_id: 1,
            reported_user_id: 2,
            reason: "реклама".to_owned(),
            target_text: Some("текст <не должен> ломать rich".to_owned()),
            target_media: "текст".to_owned(),
            target_reply_to_message_id: None,
            target_created_at: chrono::DateTime::from_timestamp(1_735_689_600, 0).unwrap(),
            reporter_snapshot: json!({"first_name": "Reporter"}),
            target_snapshot: json!({"first_name": "Target"}),
            resolution: ReportResolution::Pending,
            profile_username: None,
            profile_photo_file_id: None,
            profile_first_name: Some("Target".to_owned()),
            profile_last_name: None,
            profile_is_bot: Some(false),
            profile_is_premium: None,
            profile_language_code: None,
            profile_bio: None,
            personal_channel_title: None,
            personal_channel_username: None,
            personal_channel_has_adult_links: None,
            first_seen_at: None,
            last_seen_at: None,
            message_count: Some(1),
            reply_count: Some(0),
            link_count: Some(0),
            media_count: Some(0),
            is_spammer: Some(false),
            spam_score: Some(0),
            spam_type: None,
            spam_reason: None,
            spam_types: None,
            spam_profile_labels: None,
            member_status: Some("member".to_owned()),
            is_admin: Some(false),
            is_present: Some(true),
            member_observed_at: None,
            audit_analyzed_at: None,
            audit_risk_score: None,
            audit_risk_level: None,
            audit_primary_risk_class: None,
            audit_risk_labels: None,
            audit_risk_reasons: None,
            profile_summary: String::new(),
            activity_summary: String::new(),
            spam_summary: String::new(),
        }
        .with_summaries(&test_time())
    }

    #[test]
    fn renders_rich_blocks_and_moderation_keyboard() {
        let rendered = render_report(&card(), &test_time());
        let serialized = serde_json::to_value(&rendered).expect("serialize rich report");
        let quote = serialized["blocks"]
            .as_array()
            .and_then(|blocks| {
                blocks
                    .iter()
                    .find(|block| block["type"] == "expandable_blockquote")
            })
            .expect("report includes expandable quote");
        assert!(quote.get("blocks").is_some());
        assert!(
            quote.get("text").is_none(),
            "RC2 wire format must not emit legacy quote text"
        );
        assert_eq!(
            quote["blocks"][0]["type"], "paragraph",
            "the quote text is carried in a paragraph block"
        );
        assert_eq!(
            quote["blocks"][0]["text"],
            json!([card().target_text.as_deref().unwrap()])
        );
        assert_eq!(quote["credit"], "исходное сообщение");

        let blocks = rendered.blocks_ref().expect("typed rich blocks");
        assert!(
            blocks
                .iter()
                .any(|block| matches!(block, InputRichBlock::ExpandableBlockquote(_)))
        );
        let keyboard = render_report_keyboard(&card());
        assert!(keyboard.inline_keyboard[1].iter().any(|button| {
            matches!(&button.kind, teloxide::types::InlineKeyboardButtonKind::CallbackData(value) if value == "report:42:accept")
        }));
        rendered
            .validate_with(&teloxide::RichMessageContext::Send)
            .expect("report card must pass Bot API rich-message validation");
    }

    #[test]
    fn html_fallback_escapes_report_content_and_stays_within_send_message_limit() {
        let mut card = card();
        card.target_text = Some("<script>текст & ещё</script>".repeat(100));
        card.reason = "<b>причина & текст</b>".to_owned();

        let fallback = render_report_html_fallback(&card, &test_time());

        assert!(fallback.contains("&lt;script&gt;"));
        assert!(fallback.contains("причина &amp; текст"));
        assert!(!fallback.contains("<script>"));
        assert!(fallback.chars().count() <= crate::telegram::html::TELEGRAM_TEXT_LIMIT);
    }

    #[test]
    fn generated_report_html_escapes_untrusted_text_and_stays_bounded() {
        let seed = std::env::var("NEDOBOT_PROPTEST_SEED")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0x13_01_02_03_04_05_06_07);
        let html_char = prop_oneof![
            Just('<'),
            Just('>'),
            Just('&'),
            Just('"'),
            Just('\''),
            Just('🦀'),
            Just('Ж'),
            Just('\n'),
        ];
        let strategy = prop::collection::vec(html_char, 0..=80)
            .prop_map(|chars| chars.into_iter().collect::<String>());
        let mut runner = TestRunner::new(Config {
            cases: 256,
            rng_seed: RngSeed::Fixed(seed),
            failure_persistence: None,
            ..Config::default()
        });

        runner
            .run(&strategy, |tail| {
                let untrusted = format!("<script>{tail}</script> & \"quoted\"");
                let mut report = card();
                report.reason = untrusted.clone();
                report.target_text = Some(untrusted.clone());

                let html = render_report_html_fallback(&report, &test_time());
                let escaped = crate::telegram::html::escape(&untrusted);
                prop_assert!(html.contains(&escaped));
                prop_assert!(!html.contains(&untrusted));
                prop_assert!(!html.contains("<script>"));
                prop_assert!(
                    html.chars().count() <= crate::telegram::html::TELEGRAM_TEXT_LIMIT
                );
                Ok(())
            })
            .unwrap_or_else(|error| {
                panic!(
                    "case_id=report-render-html-escape seed={seed} sha={} replay=sh scripts/replay_quality_case.sh report-render-html-escape {seed}: {error}",
                    std::env::var("NEDOBOT_TEST_SHA")
                        .unwrap_or_else(|_| "local-unpinned".to_owned())
                )
            });
    }

    #[test]
    fn puts_original_message_link_before_report_details() {
        let rendered = render_report(&card(), &test_time());
        let serialized = serde_json::to_string(&rendered).expect("serialize rich report");

        assert!(serialized.contains("↗ Оригинал сообщения"));
        assert!(serialized.find("Оригинал сообщения") < serialized.find("Цель:"));
        rendered
            .validate_with(&teloxide::RichMessageContext::Send)
            .expect("report card with original-message link must pass validation");
    }

    #[test]
    fn renders_audit_details_in_russian() {
        let mut card = card();
        card.audit_risk_score = Some(71);
        card.audit_risk_level = Some("high".to_owned());
        card.audit_primary_risk_class = Some("fresh_account_risk".to_owned());
        card.audit_risk_labels = Some(json!([
            "only_channel_post_comments",
            "single_message_account"
        ]));
        card.audit_risk_reasons = Some(json!([
            "Only one observed chat message",
            "New user only comments under channel posts"
        ]));
        let card = card.with_summaries(&test_time());

        let serialized = serde_json::to_string(&render_report(&card, &test_time()))
            .expect("serialize rich report");

        assert!(serialized.contains("риск высокий"));
        assert!(serialized.contains("риск нового аккаунта"));
        assert!(serialized.contains("комментирует только посты канала"));
        assert!(serialized.contains("в чате замечено только одно сообщение"));
        assert!(!serialized.contains("audit labels"));
        assert!(!serialized.contains("Only one observed chat message"));
    }

    #[test]
    fn profile_photo_does_not_break_rich_report_delivery() {
        let mut card = card();
        card.profile_photo_file_id = Some("avatar-file-id".to_owned());
        let rendered = render_report(&card, &test_time());
        let value = serde_json::to_value(&rendered).expect("serialize rich report");

        assert!(
            value["blocks"]
                .as_array()
                .expect("rich report blocks")
                .iter()
                .all(|block| block["type"] != "photo")
        );
        rendered
            .validate_with(&teloxide::RichMessageContext::Send)
            .expect("report card with avatar must pass Bot API rich-message validation");
    }
    #[test]
    fn report_card_matches_golden_fixtures() {
        let card = card();
        let html = render_report_html_fallback(&card, &test_time());
        let rich = format!(
            "{}\n",
            serde_json::to_string_pretty(&render_report(&card, &test_time())).unwrap()
        );
        if std::env::var_os("GOLDEN_DUMP").is_some() {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/features/reports/fixtures");
            std::fs::write(dir.join("report.html.golden.txt"), &html).unwrap();
            std::fs::write(dir.join("report.rich.json.golden.txt"), &rich).unwrap();
            return;
        }
        assert_eq!(html, include_str!("fixtures/report.html.golden.txt"));
        assert_eq!(rich, include_str!("fixtures/report.rich.json.golden.txt"));
    }

    #[test]
    fn reporter_with_username_links_to_tme_in_both_dialects() {
        let mut card = card();
        card.reporter_snapshot = json!({"first_name": "Reporter", "username": "reporter1"});
        let html = render_report_html_fallback(&card, &test_time());
        assert!(
            html.contains(r#"<a href="https://t.me/reporter1">@reporter1</a>"#),
            "{html}"
        );
        let rich = serde_json::to_string(&render_report(&card, &test_time())).unwrap();
        assert!(rich.contains("https://t.me/reporter1"), "{rich}");
        // Invalid usernames fall back to the tg:// deep link.
        card.reporter_snapshot = json!({"first_name": "Reporter", "username": "bad/name"});
        let html = render_report_html_fallback(&card, &test_time());
        assert!(
            html.contains(r#"<a href="tg://user?id=1">@bad/name</a>"#),
            "{html}"
        );
        let rich = serde_json::to_string(&render_report(&card, &test_time())).unwrap();
        assert!(rich.contains("tg://user?id=1"), "{rich}");
        assert!(!rich.contains("t.me/bad"), "{rich}");
    }
    fn escaping_card() -> ReportCard {
        let mut card = card();
        card.reason = "<реклама & \"бан\">".to_owned();
        card.target_text = Some("цитата <b>& \"кавычки\"".to_owned());
        card.profile_bio = Some("bio <i>& \"x\"".to_owned());
        card.profile_first_name = Some("<Target&>".to_owned());
        card.with_summaries(&test_time())
    }

    #[test]
    fn report_escaping_matches_golden_fixtures() {
        let card = escaping_card();
        let html = render_report_html_fallback(&card, &test_time());
        let rich = format!(
            "{}\n",
            serde_json::to_string_pretty(&render_report(&card, &test_time())).unwrap()
        );
        if std::env::var_os("GOLDEN_DUMP").is_some() {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/features/reports/fixtures");
            std::fs::write(dir.join("report_escaping.html.golden.txt"), &html).unwrap();
            std::fs::write(dir.join("report_escaping.rich.json.golden.txt"), &rich).unwrap();
            return;
        }
        assert_eq!(
            html,
            include_str!("fixtures/report_escaping.html.golden.txt")
        );
        assert_eq!(
            rich,
            include_str!("fixtures/report_escaping.rich.json.golden.txt")
        );
    }
    #[test]
    fn activity_summary_distinguishes_unknown_counts_from_zero() {
        let mut card = card();
        card.message_count = None;
        card.reply_count = Some(0);
        card.link_count = None;
        card.media_count = Some(4);
        let card = card.with_summaries(&test_time());
        let summary = &card.activity_summary;
        assert!(summary.contains("сообщений: нет данных"), "{summary}");
        assert!(summary.contains("ответов: 0"), "{summary}");
        assert!(summary.contains("ссылок: нет данных"), "{summary}");
        assert!(summary.contains("медиа: 4"), "{summary}");
    }
    #[test]
    fn compact_json_humanizes_objects_and_scalars() {
        use crate::features::reports::repo::compact_json;
        let object = json!({"crypto": 3});
        assert_eq!(
            compact_json(Some(&object), 180).as_deref(),
            Some("crypto: 3")
        );
        let labels = json!({"adult": true, "proxy": false, "note": null});
        let rendered = compact_json(Some(&labels), 180).expect("labels render");
        assert!(rendered.contains("adult: да"), "{rendered}");
        assert!(rendered.contains("proxy: нет"), "{rendered}");
        assert!(rendered.contains("note: —"), "{rendered}");
        assert!(
            !rendered.contains('{') && !rendered.contains('}'),
            "{rendered}"
        );
        assert_eq!(
            compact_json(Some(&json!("plain")), 180).as_deref(),
            Some("plain")
        );
        assert_eq!(compact_json(Some(&json!(42)), 180).as_deref(), Some("42"));
        let nested = json!({"a": {"b": 1}, "c": [1, 2]});
        let rendered = compact_json(Some(&nested), 180).expect("nested renders");
        assert!(
            rendered.contains("a: …") && rendered.contains("c: …"),
            "{rendered}"
        );
        let many: serde_json::Map<String, Value> = (0..8)
            .map(|index| (format!("k{index}"), json!(index)))
            .collect();
        let rendered = compact_json(Some(&Value::Object(many)), 180).expect("many renders");
        assert!(rendered.contains("… (+2)"), "{rendered}");
        assert_eq!(compact_json(Some(&json!("   ")), 180), None);
        assert_eq!(compact_json(Some(&json!(null)), 180), None);
        assert_eq!(compact_json(Some(&json!({})), 180), None);
        assert_eq!(compact_json(None, 180), None);
    }
}
