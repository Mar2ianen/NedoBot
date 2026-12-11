#![no_main]

use libfuzzer_sys::fuzz_target;
use teloxide_url::{MAX_ITEMS, find, find_urls, parse_url, utf16_range};

/// Independent UTF-16 oracle: map every UTF-16 unit position to its byte
/// position (or mid-surrogate), built from char_indices — never calls the
/// production conversion.
fn oracle_utf16_range(text: &str, offset: usize, length: usize) -> Option<std::ops::Range<usize>> {
    let end = offset.checked_add(length)?;
    let mut positions: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let mut units = 0_usize;
    for (byte, ch) in text.char_indices() {
        positions.insert(units, byte);
        units += ch.len_utf16();
    }
    positions.insert(units, text.len());
    // Mid-surrogate or out-of-bounds offsets are absent from the map: that
    // is exactly the None case (regression: crash input that used to panic
    // here in the oracle itself, seed utf16_regression).
    Some(*positions.get(&offset)?..*positions.get(&end)?)
}

fuzz_target!(|input: &[u8]| {
    if input.len() > 16 * 1024 {
        return;
    }
    let Ok(text) = std::str::from_utf8(input) else {
        return;
    };

    // Deterministic: same input, identical extraction on re-run.
    assert_eq!(find_urls(text), find_urls(text));

    for found in [find_urls(text), find(text)] {
        assert!(found.len() <= MAX_ITEMS);
        let mut previous_start = 0_usize;
        for item in &found {
            if let Some(span) = &item.span {
                assert!(span.start >= previous_start, "spans must be sorted");
                previous_start = span.start;
                assert!(span.end <= text.len());
                assert!(text.is_char_boundary(span.start));
                assert!(text.is_char_boundary(span.end));
                assert_eq!(&text[span.clone()], item.value.as_str());
            }
            if item.kind == teloxide_url::Kind::Url {
                assert!(parse_url(&item.value).is_some());
            }
            assert!(!item.value.is_empty());
        }
    }

    // UTF-16 range differential against the independent oracle. Offsets are
    // derived deterministically from the input bytes.
    let total_units = text.encode_utf16().count();
    let pick = |salt: usize| -> usize {
        input
            .iter()
            .rev()
            .nth(salt % input.len().max(1))
            .copied()
            .unwrap_or(0) as usize
    };
    if !input.is_empty() {
        let offset = pick(0) % (total_units + 3);
        let length = pick(1) % (total_units + 3);
        assert_eq!(
            utf16_range(text, offset, length),
            oracle_utf16_range(text, offset, length),
            "utf16 offset={offset} length={length} text={text:?}"
        );
    }
});
