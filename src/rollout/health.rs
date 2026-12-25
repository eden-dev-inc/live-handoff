//! Bounded observations for the current operator-selected wave.

use super::Outcome;
use std::time::{Duration, Instant};

/// Limits for candidate requests. Only completed exchanges provide samples.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Limits {
    /// Length of each observation window, starting at operator advance.
    pub window: Duration,
    /// Minimum number of results in the most recent complete window.
    pub min_samples: u64,
    /// Maximum failed fraction in basis points, e.g. 100 allows 1%.
    pub max_error_bps: u16,
    /// Maximum elapsed time of any completed exchange.
    pub max_latency: Duration,
}

impl Limits {
    pub(super) fn valid(self) -> bool {
        !self.window.is_zero()
            && self.min_samples > 0
            && self.max_error_bps < 10_000
            && !self.max_latency.is_zero()
    }

    fn breach(self, stats: Stats) -> Option<Health> {
        if stats.max_latency > self.max_latency {
            Some(Health::LatencyLimit)
        } else if u128::from(stats.failed) * 10_000
            > u128::from(stats.completed) * u128::from(self.max_error_bps)
        {
            Some(Health::ErrorLimit)
        } else {
            None
        }
    }
}

/// End-to-end measurements for one handler or one observation window.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Stats {
    /// Completed requests, including failures and abandoned guards.
    pub completed: u64,
    /// Failed or abandoned requests.
    pub failed: u64,
    /// Sum of elapsed durations from selection to completion.
    pub total_latency: Duration,
    /// Worst observed request duration.
    pub max_latency: Duration,
}

impl Stats {
    pub(super) fn record(&mut self, outcome: Outcome, elapsed: Duration) {
        self.completed = self.completed.saturating_add(1);
        if outcome == Outcome::Failed {
            self.failed = self.failed.saturating_add(1);
        }
        self.total_latency = self.total_latency.saturating_add(elapsed);
        self.max_latency = self.max_latency.max(elapsed);
    }
}

/// Eligibility to expand an existing wave. A healthy result never advances it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "telemetry", derive(fast_telemetry::DeriveLabel))]
#[cfg_attr(feature = "telemetry", label_name = "health")]
pub enum Health {
    /// No complete window in the current wave yet.
    WarmingUp,
    /// Too few completed candidate requests in the previous window.
    InsufficientSamples,
    /// The failure fraction exceeded the configured limit.
    ErrorLimit,
    /// At least one result exceeded the latency limit.
    LatencyLimit,
    /// Enough recent evidence with no observed breach.
    Healthy,
}

/// Two fixed-size counters replace a per-request history. Completions at
/// the exact boundary go in the next window. An idle interval cannot keep
/// an old healthy sample alive or require a loop proportional to its length.
pub(super) struct Observations {
    limits: Limits,
    start: Instant,
    pub(super) previous: Option<Stats>,
    pub(super) current: Stats,
}

impl Observations {
    pub(super) fn new(limits: Limits, now: Instant) -> Self {
        Self {
            limits,
            start: now,
            previous: None,
            current: Stats::default(),
        }
    }

    pub(super) fn reset(&mut self, now: Instant) {
        *self = Self::new(self.limits, now);
    }

    #[cfg(test)]
    pub(super) fn elapse(&mut self, windows: u32) {
        self.start -= windows * self.limits.window;
    }

    pub(super) fn rotate(&mut self, now: Instant) {
        let window = self.limits.window;
        let elapsed = now.duration_since(self.start);
        if elapsed >= window {
            let finished = std::mem::take(&mut self.current);
            if elapsed - window >= window {
                self.previous = Some(Stats::default());
                // Align to the original wave even if nobody polled for many
                // windows. The remainder fits in the original Duration.
                let ns = elapsed.as_nanos() % window.as_nanos();
                let offset =
                    Duration::new((ns / 1_000_000_000) as u64, (ns % 1_000_000_000) as u32);
                self.start = now - offset;
            } else {
                self.previous = Some(finished);
                self.start += window;
            }
        }
    }

    pub(super) fn health(&self) -> Health {
        if let Some(issue) = self.limits.breach(self.current) {
            return issue;
        }
        let Some(last) = self.previous else {
            return Health::WarmingUp;
        };
        if let Some(issue) = self.limits.breach(last) {
            return issue;
        }
        if last.completed < self.limits.min_samples {
            return Health::InsufficientSamples;
        }
        Health::Healthy
    }
}
