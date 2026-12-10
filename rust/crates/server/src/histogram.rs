//! A histogram of durations for `GET /metrics`, in Prometheus text format.
//!
//! Counts only, kept since the process started: how many observations fell in
//! each bucket, and their total. A reader derives rates, means and percentiles
//! from the change between two scrapes.

use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Upper bounds, in seconds: 1-2-5 steps from 100 ms to nearly three hours.
/// What is timed here runs from a cache-warm job (a fraction of a second) to a
/// job that waits out the pending timeout (two hours in production).
const BOUNDS: [f64; 16] = [
    0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0,
    10000.0,
];

struct Histogram {
    /// Observations per bucket, NOT cumulative; the last is everything above
    /// the highest bound.
    buckets: [AtomicU64; BOUNDS.len() + 1],
    sum_micros: AtomicU64,
}

impl Histogram {
    const fn new() -> Self {
        Self {
            buckets: [const { AtomicU64::new(0) }; BOUNDS.len() + 1],
            sum_micros: AtomicU64::new(0),
        }
    }

    fn observe(&self, elapsed: Duration) {
        let seconds = elapsed.as_secs_f64();
        let bucket = BOUNDS.partition_point(|bound| *bound < seconds);
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
        self.sum_micros
            .fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
    }

    /// The series of one histogram under `label` (`probe="false"`): a
    /// cumulative `_bucket` per bound, `_sum` in seconds and `_count`.
    fn series(&self, name: &str, label: &str, text: &mut String) {
        let mut count = 0;
        for (bucket, bound) in self.buckets.iter().zip(BOUNDS) {
            count += bucket.load(Ordering::Relaxed);
            let _ = writeln!(text, "{name}_bucket{{{label},le=\"{bound}\"}} {count}");
        }
        count += self.buckets[BOUNDS.len()].load(Ordering::Relaxed);
        let sum = self.sum_micros.load(Ordering::Relaxed) as f64 / 1e6;
        let _ = writeln!(
            text,
            "{name}_bucket{{{label},le=\"+Inf\"}} {count}\n{name}_sum{{{label}}} {sum}\n{name}_count{{{label}}} {count}"
        );
    }
}

/// One histogram for real use and one for a prober's traffic, indexed by
/// whether the request was marked a probe.
pub(crate) struct ByProbe([Histogram; 2]);

impl ByProbe {
    pub(crate) const fn new() -> Self {
        Self([Histogram::new(), Histogram::new()])
    }

    pub(crate) fn observe(&self, probe: bool, elapsed: Duration) {
        self.0[probe as usize].observe(elapsed);
    }

    /// Both histograms as one metric, told apart by a `probe` label.
    pub(crate) fn render(&self, name: &str, help: &str) -> String {
        let mut text = format!("# HELP {name} {help}\n# TYPE {name} histogram\n");
        for probe in [false, true] {
            self.0[probe as usize].series(name, &format!("probe=\"{probe}\""), &mut text);
        }
        text
    }
}
