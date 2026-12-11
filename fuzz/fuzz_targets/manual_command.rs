#![no_main]

use libfuzzer_sys::fuzz_target;
use tg_ai_bot_teloxide::features::manual_moderation::types::{
    CommandKind, MAX_DURATION, MAX_TARGETS_PER_BATCH, MIN_DURATION, parse_command,
    parse_compound_duration,
};

// Oracle: structural invariants from the manual-moderation grammar —
// accepted commands stay within batch/limit/duration bounds and targets
// are normalized; rejected inputs must not panic.
fuzz_target!(|input: &[u8]| {
    if input.len() > 4096 {
        return;
    }
    let Ok(text) = std::str::from_utf8(input) else {
        return;
    };
    // Duration sub-grammar first (pure, cheap).
    if let Some(duration) = parse_compound_duration(text.trim()) {
        assert!(duration > std::time::Duration::ZERO);
    }

    let kinds = [
        CommandKind::Mute,
        CommandKind::Ban,
        CommandKind::Warn,
        CommandKind::Unmute,
        CommandKind::Unban,
        CommandKind::Unwarn,
        CommandKind::Warns,
        CommandKind::Modlog,
        CommandKind::Undo,
    ];
    // Kind is chosen by the first input byte so one target covers the matrix.
    let kind = kinds[usize::from(input.first().copied().unwrap_or(0)) % kinds.len()];
    if let Ok(parsed) = parse_command(kind, text) {
        assert!(parsed.targets.len() <= MAX_TARGETS_PER_BATCH);
        if kind == CommandKind::Modlog {
            assert!(parsed.targets.len() <= 1);
            assert!((1..=100).contains(&parsed.limit));
        }
        if kind == CommandKind::Undo {
            assert!(parsed.targets.is_empty() && parsed.warn_id.is_none() && !parsed.warn_all);
        }
        if parsed.warn_all {
            assert!(parsed.warn_id.is_none());
        }
        if let Some(duration) = parsed.duration {
            assert!((MIN_DURATION..=MAX_DURATION).contains(&duration));
        }
        for target in &parsed.targets {
            let valid = target.strip_prefix('@').is_some_and(|name| {
                !name.is_empty()
                    && name.len() <= 32
                    && name
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                    && !name.chars().any(|ch| ch.is_ascii_uppercase())
            }) || target
                .parse::<i64>()
                .is_ok_and(|id| id > 0 && id.to_string() == *target);
            assert!(valid, "unnormalized target {target:?}");
        }
    }
});
