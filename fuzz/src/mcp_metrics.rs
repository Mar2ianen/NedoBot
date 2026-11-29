#![allow(dead_code)] // Each fuzz binary uses a target-specific subset of counters.

use std::sync::atomic::{AtomicU64, Ordering};

const MAX_SELECTORS: usize = 32;

#[derive(Clone, Copy)]
pub enum Outcome {
    Accepted,
    Invalid,
    ParseRejected,
    Skipped,
}

pub struct Metrics {
    target: &'static str,
    report_every: u64,
    samples: AtomicU64,
    accepted: AtomicU64,
    invalid: AtomicU64,
    parse_rejected: AtomicU64,
    skipped: AtomicU64,
    selector_samples: [AtomicU64; MAX_SELECTORS],
    selector_accepted: [AtomicU64; MAX_SELECTORS],
    selector_invalid: [AtomicU64; MAX_SELECTORS],
    selector_parse_rejected: [AtomicU64; MAX_SELECTORS],
    selector_skipped: [AtomicU64; MAX_SELECTORS],
}

impl Metrics {
    pub const fn new(target: &'static str) -> Self {
        Self::new_every(target, 1_000)
    }

    pub const fn new_every(target: &'static str, report_every: u64) -> Self {
        Self {
            target,
            report_every,
            samples: AtomicU64::new(0),
            accepted: AtomicU64::new(0),
            invalid: AtomicU64::new(0),
            parse_rejected: AtomicU64::new(0),
            skipped: AtomicU64::new(0),
            selector_samples: [const { AtomicU64::new(0) }; MAX_SELECTORS],
            selector_accepted: [const { AtomicU64::new(0) }; MAX_SELECTORS],
            selector_invalid: [const { AtomicU64::new(0) }; MAX_SELECTORS],
            selector_parse_rejected: [const { AtomicU64::new(0) }; MAX_SELECTORS],
            selector_skipped: [const { AtomicU64::new(0) }; MAX_SELECTORS],
        }
    }

    pub fn record(&self, selector: Option<u8>, outcome: Outcome) {
        self.samples.fetch_add(1, Ordering::Relaxed);
        let total = match outcome {
            Outcome::Accepted => &self.accepted,
            Outcome::Invalid => &self.invalid,
            Outcome::ParseRejected => &self.parse_rejected,
            Outcome::Skipped => &self.skipped,
        };
        total.fetch_add(1, Ordering::Relaxed);

        if let Some(selector) = selector.and_then(|value| self.selector_samples.get(value as usize).map(|_| value as usize)) {
            self.selector_samples[selector].fetch_add(1, Ordering::Relaxed);
            let counts = match outcome {
                Outcome::Accepted => &self.selector_accepted[selector],
                Outcome::Invalid => &self.selector_invalid[selector],
                Outcome::ParseRejected => &self.selector_parse_rejected[selector],
                Outcome::Skipped => &self.selector_skipped[selector],
            };
            counts.fetch_add(1, Ordering::Relaxed);
        }

        let samples = self.samples.load(Ordering::Relaxed);
        if self.report_every > 0 && (samples == self.report_every || samples % 100_000 == 0) {
            self.report(samples);
        }
    }

    pub fn report_now(&self) {
        self.report(self.samples.load(Ordering::Relaxed));
    }

    fn report(&self, samples: u64) {
        let selectors = (0..MAX_SELECTORS)
            .filter_map(|selector| {
                let count = self.selector_samples[selector].load(Ordering::Relaxed);
                (count > 0).then(|| {
                    format!(
                        "{selector}:a{}/i{}/p{}/s{}",
                        self.selector_accepted[selector].load(Ordering::Relaxed),
                        self.selector_invalid[selector].load(Ordering::Relaxed),
                        self.selector_parse_rejected[selector].load(Ordering::Relaxed),
                        self.selector_skipped[selector].load(Ordering::Relaxed),
                    )
                })
            })
            .collect::<Vec<_>>()
            .join(",");
        eprintln!(
            "MCP_FUZZ_METRICS target={} samples={samples} accepted={} invalid={} parse_rejected={} skipped={} selectors=[{selectors}] oracle_failures=0",
            self.target,
            self.accepted.load(Ordering::Relaxed),
            self.invalid.load(Ordering::Relaxed),
            self.parse_rejected.load(Ordering::Relaxed),
            self.skipped.load(Ordering::Relaxed),
        );
    }
}
