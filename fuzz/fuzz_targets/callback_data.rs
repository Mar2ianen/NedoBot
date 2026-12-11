#![no_main]

use libfuzzer_sys::fuzz_target;
use tg_ai_bot_teloxide::features::{
    reports, risk_captcha::fuzz_support::parse_rc_callback, spam_review,
};

// Oracle: builder -> parser roundtrip, plus cross-prefix rejection and
// value bounds on anything accepted. Input bytes are split into a
// callback string and a builder seed so both directions get exercised.
fuzz_target!(|input: &[u8]| {
    if input.len() > 4096 {
        return;
    }
    let Ok(text) = std::str::from_utf8(input) else {
        return;
    };

    // 1) Arbitrary input: never panics; accepted values stay in bounds and
    //    never cross parsers.
    if let Some((id, action)) = reports::parse_callback(text) {
        assert!(id > 0);
        assert!(matches!(
            action,
            reports::ReportAction::Accept | reports::ReportAction::Reject
        ));
        assert!(spam_review::parse_callback(text).is_none());
        assert!(parse_rc_callback(text).is_none());
    }
    if let Some((_, decision)) = spam_review::parse_callback(text) {
        assert!(reports::parse_callback(text).is_none());
        assert!(parse_rc_callback(text).is_none());
        let _ = decision;
    }
    if let Some((_, option)) = parse_rc_callback(text) {
        assert!((0..4).contains(&option));
        assert!(reports::parse_callback(text).is_none());
        assert!(spam_review::parse_callback(text).is_none());
    }

    // 2) Builder roundtrip from a deterministic seed derived from the input.
    let mut seed = [0_u8; 24];
    for (index, byte) in input.iter().take(seed.len()).enumerate() {
        seed[index] = *byte;
    }
    let report_id = (u64::from_le_bytes(seed[..8].try_into().unwrap()) % (i64::MAX as u64)) as i64 + 1;
    for (wire, action) in [
        (
            format!("report:{report_id}:accept"),
            reports::ReportAction::Accept,
        ),
        (
            format!("report:{report_id}:reject"),
            reports::ReportAction::Reject,
        ),
    ] {
        assert_eq!(reports::parse_callback(&wire), Some((report_id, action)));
    }
    for decision in ["spam", "normal", ""] {
        let wire = format!("spam_review:{report_id}:{decision}");
        assert_eq!(
            spam_review::parse_callback(&wire),
            Some((report_id, decision))
        );
    }
    // Canonical UUID text built from the seed hex (synthetic, no real ids).
    let hex: String = seed[8..24]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let uuid = format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    );
    for option in 0..4_i16 {
        let wire = format!("rc:{uuid}:{option}");
        let parsed = parse_rc_callback(&wire).expect("built rc callback must parse");
        assert_eq!(parsed.1, option);
        assert_eq!(parsed.0.to_string(), uuid);
    }
    for option in [-1_i16, 4, 99] {
        let wire = format!("rc:{uuid}:{option}");
        assert!(parse_rc_callback(&wire).is_none());
    }
});
