#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Html(String);

pub const TELEGRAM_TEXT_LIMIT: usize = 4096;
pub const SAFE_TEXT_LIMIT: usize = 3900;

impl Html {
    pub fn empty() -> Self {
        Self(String::new())
    }

    pub fn text(value: impl AsRef<str>) -> Self {
        Self(escape(value.as_ref()))
    }

    #[cfg(any(feature = "auto-comment", feature = "voice", feature = "moderation"))]
    pub(crate) fn raw_trusted(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn bold(value: impl AsRef<str>) -> Self {
        Self(format!("<b>{}</b>", escape(value.as_ref())))
    }

    pub fn code(value: impl AsRef<str>) -> Self {
        Self(format!("<code>{}</code>", escape(value.as_ref())))
    }

    pub fn link(label: impl AsRef<str>, url: impl AsRef<str>) -> Self {
        Self(format!(
            r#"<a href="{}">{}</a>"#,
            escape(url.as_ref()),
            escape(label.as_ref())
        ))
    }

    pub fn custom_emoji(emoji_id: impl AsRef<str>, fallback: &str) -> Self {
        Self(format!(
            r#"<tg-emoji emoji-id="{}">{}</tg-emoji>"#,
            escape(emoji_id.as_ref()),
            escape(fallback)
        ))
    }

    pub fn expandable_blockquote(text: impl AsRef<str>) -> Self {
        Self(format!(
            "<blockquote expandable>{}</blockquote>",
            escape(text.as_ref())
        ))
    }

    pub fn push(&mut self, part: Html) {
        self.0.push_str(part.as_str());
    }

    pub fn line(&mut self, part: Html) {
        if !self.0.is_empty() {
            self.0.push('\n');
        }
        self.push(part);
    }

    pub fn blank_line(&mut self) {
        if !self.0.is_empty() {
            self.0.push_str("\n\n");
        }
    }

    pub fn into_string(self) -> String {
        self.0
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn bold(text: impl AsRef<str>) -> Html {
    Html::bold(text)
}

pub fn code(text: impl AsRef<str>) -> Html {
    Html::code(text)
}

pub fn link(label: impl AsRef<str>, url: impl AsRef<str>) -> Html {
    Html::link(label, url)
}

pub fn expandable_blockquote(text: impl AsRef<str>) -> Html {
    Html::expandable_blockquote(text)
}

pub fn lines(parts: impl IntoIterator<Item = Html>) -> Html {
    let mut html = Html::empty();
    for part in parts {
        html.line(part);
    }
    html
}

pub fn paragraphs(parts: impl IntoIterator<Item = Html>) -> Html {
    let mut html = Html::empty();
    for part in parts {
        html.blank_line();
        html.push(part);
    }
    html
}

pub fn is_safe_len(html: &str) -> bool {
    html.chars().count() <= SAFE_TEXT_LIMIT
}

pub fn truncate_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }

    text.chars()
        .take(max_chars.saturating_sub(1))
        .collect::<String>()
        + "…"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_escapes_html() {
        assert_eq!(
            Html::text(r#"<b>"x" & y</b>"#).into_string(),
            "&lt;b&gt;&quot;x&quot; &amp; y&lt;/b&gt;"
        );
    }

    #[test]
    fn link_escapes_label_and_url() {
        assert_eq!(
            Html::link("<chat>", r#"https://example.com?a=1&b="x""#).into_string(),
            r#"<a href="https://example.com?a=1&amp;b=&quot;x&quot;">&lt;chat&gt;</a>"#
        );
    }

    #[test]
    fn code_and_bold_escape_content() {
        assert_eq!(Html::bold("<x>").into_string(), "<b>&lt;x&gt;</b>");
        assert_eq!(Html::code("<x>").into_string(), "<code>&lt;x&gt;</code>");
    }

    #[test]
    fn custom_emoji_escapes_id() {
        assert_eq!(
            Html::custom_emoji(r#"123"456"#, "😎").into_string(),
            r#"<tg-emoji emoji-id="123&quot;456">😎</tg-emoji>"#
        );
    }

    #[test]
    fn expandable_blockquote_escapes_body() {
        assert_eq!(
            Html::expandable_blockquote("<b>x</b>").into_string(),
            "<blockquote expandable>&lt;b&gt;x&lt;/b&gt;</blockquote>"
        );
    }

    #[test]
    fn truncate_keeps_short_text_and_cuts_long_text() {
        assert_eq!(truncate_text("abc", 10), "abc");
        assert_eq!(truncate_text("abcdef", 4), "abc…");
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

    #[test]
    fn generated_escape_matches_per_char_oracle() {
        use proptest::{
            prelude::*,
            test_runner::{Config, RngSeed, TestRunner},
        };

        // Independent oracle: per-char mapping, '&' expanded in the same pass
        // (catches replacement-order defects in the chained replace()).
        fn oracle(text: &str) -> String {
            let mut out = String::new();
            for ch in text.chars() {
                match ch {
                    '&' => out.push_str("&amp;"),
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    '"' => out.push_str("&quot;"),
                    other => out.push(other),
                }
            }
            out
        }

        let mut runner = TestRunner::new(Config {
            cases: 256,
            rng_seed: RngSeed::Fixed(property_seed()),
            failure_persistence: None,
            ..Config::default()
        });
        runner
            .run(&".*", |text| {
                let escaped = escape(&text);
                prop_assert_eq!(&escaped, &oracle(&text));
                // No raw metacharacters may survive outside the entities.
                prop_assert!(!escaped.contains('<'));
                prop_assert!(!escaped.contains('>'));
                prop_assert!(!escaped.contains('"'));
                Ok(())
            })
            .expect("generated escape property");
    }

    #[test]
    fn generated_truncate_matches_char_count_oracle_and_pins_zero_limit() {
        use proptest::{
            prelude::*,
            test_runner::{Config, RngSeed, TestRunner},
        };

        let mut runner = TestRunner::new(Config {
            cases: 256,
            rng_seed: RngSeed::Fixed(property_seed()),
            failure_persistence: None,
            ..Config::default()
        });
        runner
            .run(&(any::<String>(), 0_usize..64), |(text, max_chars)| {
                let total = text.chars().count();
                let truncated = truncate_text(&text, max_chars);
                if total <= max_chars {
                    prop_assert_eq!(truncated, text);
                } else if max_chars == 0 {
                    // Characterization pin: limit 0 yields "…" (1 char),
                    // a consequence of saturating_sub(1). Do not "fix" here.
                    prop_assert_eq!(truncated.as_str(), "…");
                } else {
                    prop_assert_eq!(truncated.chars().count(), max_chars);
                    prop_assert!(truncated.ends_with('…'));
                    let prefix: String = text.chars().take(max_chars - 1).collect();
                    prop_assert!(truncated.starts_with(&prefix));
                }
                Ok(())
            })
            .expect("generated truncate property");
    }

    #[test]
    fn generated_is_safe_len_counts_chars_not_bytes_at_the_boundary() {
        use proptest::{
            prelude::*,
            test_runner::{Config, RngSeed, TestRunner},
        };

        // Deterministic boundary pins with multibyte chars: 3900 chars of
        // 'я' are 7800 bytes — a byte-counting mutant fails here, and a
        // `<` mutant fails the exact-limit pin.
        assert!(is_safe_len(&"я".repeat(SAFE_TEXT_LIMIT)));
        assert!(!is_safe_len(&"я".repeat(SAFE_TEXT_LIMIT + 1)));
        assert!(is_safe_len(&"a".repeat(SAFE_TEXT_LIMIT)));
        assert!(!is_safe_len(&"a".repeat(SAFE_TEXT_LIMIT + 1)));

        let strategy = prop_oneof![
            (SAFE_TEXT_LIMIT - 2..SAFE_TEXT_LIMIT + 3).prop_map(|n| "я".repeat(n)),
            "[a ]{0,5000}",
            ".*",
        ];
        let mut runner = TestRunner::new(Config {
            cases: 256,
            rng_seed: RngSeed::Fixed(property_seed()),
            failure_persistence: None,
            ..Config::default()
        });
        runner
            .run(&strategy, |text| {
                let expected = text.chars().count() <= SAFE_TEXT_LIMIT;
                prop_assert_eq!(is_safe_len(&text), expected);
                Ok(())
            })
            .expect("generated safe-len property");
    }
}
